//! The Antigravity installed on this machine, in panes of a daemon: a pane with
//! `extras/harnesses/agy`'s adapter reads working and then idle from Antigravity's own reports, and
//! a pane without it reads the same off its screen; a message posted to an idle Antigravity is
//! rung in its pane, and is read and answered; and a session goes on through a compaction, a
//! restart in its pane and a daemon restart. This is what says whether an Antigravity update has
//! broken any of it.
//!
//! Out of the gate, because it reaches the network and spends turns of a real model. It runs with
//! the login `agy` already has; with none, or with no `agy` on the PATH, it fails and says which.
//! `./dev --agy` runs it; any other run of the ignored tests passes it by without trying. Each
//! pane trusts its own scratch folder through `--settings`, which Antigravity never saves.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::api_panes::current_pane;
use crate::claude_code_live::quoted;
use crate::claude_code_wake_socket::{log_of, pair_group, until_turns};
use crate::codex_live::{Watched, as_integrator, built_zeno, type_line, until_settled};
use crate::persistence::{record, state_file, stop, until_restored};
use crate::restart::restarted;
use crate::support::*;
use zeno_harness::Input;

const PLUGIN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extras/harnesses/agy/plugin");

/// The model every pane runs, unless `ZENO_AGY_MODEL` names another.
const MODEL: &str = "gemini-4-hydrogen-low";

/// Long enough for Antigravity to start, answer one short prompt and settle.
const TURN: Duration = Duration::from_mins(3);

const PANES: [&str; 2] = ["hooked", "screen"];

const FIRST_PROMPT: &str =
    "Without using any tools, write the numbers from 1 to 80, one per line, and nothing else.";

/// Whether the tier was asked for, and Antigravity can run here; panics saying what is missing
/// when it cannot.
fn asked_for(checks: &str) -> bool {
    if std::env::var_os("ZENO_AGY_TESTS").is_none() {
        eprintln!("agy: skipped, ZENO_AGY_TESTS is not set; ./dev --agy sets it");
        return false;
    }
    let Ok(version) = Command::new("agy").arg("--version").output() else {
        panic!(
            "agy: no agy on the PATH.\n  Impact: nothing checked that {checks}, so this tier did \
             not pass.\n  Fix: install the Antigravity CLI."
        )
    };
    eprintln!("agy: {}", String::from_utf8_lossy(&version.stdout).trim());
    // Asks Antigravity's service, and spends no turn.
    let models = Command::new("agy")
        .arg("models")
        .stdin(Stdio::null())
        .output()
        .expect("agy ran a moment ago");
    let said = String::from_utf8_lossy(&models.stderr) + String::from_utf8_lossy(&models.stdout);
    assert!(
        models.status.success(),
        "agy: `agy models` failed: {said}\n  Impact: nothing checked that {checks}, so this tier \
         did not pass.\n  Fix: run `agy` and sign in, or check the network if it is signed in."
    );
    true
}

/// A daemon whose panes can run Antigravity as this user does, but without `ZENO_DAEMON`: that
/// silences an adapter installed for this user, which would report beside the checkout's or in its
/// place. Their `agy` is a script that takes the variable away, so that one a restart types is
/// silenced too. `test` and this process name the script's directory, since the tests, and two runs of
/// them, can go side by side.
fn agy_daemon(test: &str) -> Daemon {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let real = std::env::split_paths(&path)
        .find(|directory| directory.join("agy").is_file())
        .expect("agy ran a moment ago");
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("agy-live-{}", std::process::id()))
        .join(test);
    std::fs::create_dir_all(&directory).unwrap();
    // Started as `agy`, which is then what a restart types, and finds this script by.
    let script = format!(
        "unset ZENO_DAEMON\nPATH={}:$PATH\nexport PATH\nexec agy \"$@\"\n",
        quoted(&real.display().to_string())
    );
    zeno_harness::write_local_script(&directory.join("agy"), &script);
    let home = std::env::var("HOME").expect("HOME is set");
    let user = std::env::var("USER").unwrap_or_default();
    let directory = directory.display().to_string();
    daemon_running_programs_in(Some(&directory), &[("HOME", &home), ("USER", &user)])
}

/// A scratch folder for one pane, with this checkout's adapter in it when `hooked`, and the
/// command that runs Antigravity there.
///
/// The checkout's hooks and status line are given back the `ZENO_DAEMON` that [`agy_daemon`] takes
/// from Antigravity, and keep what they write down in the folder.
fn project(daemon: &Daemon, name: &str, hooked: bool) -> (String, String) {
    let folder = daemon.root().join(name);
    std::fs::create_dir_all(folder.join(".agents")).unwrap();
    // Trust is keyed by the folder Antigravity resolves, through any symlink.
    let folder = std::fs::canonicalize(folder).unwrap();
    let mut settings = serde_json::json!({
        "trustedWorkspaces": [folder],
        "permissions": { "allow": [format!("command({})", built_zeno().display())] },
    });
    if hooked {
        let kept = folder.join("adapter");
        std::fs::create_dir_all(&kept).unwrap();
        let given = format!(
            "TMPDIR={} ZENO_DAEMON={}",
            quoted(&kept.display().to_string()),
            quoted(&zeno_harness::built_daemon().display().to_string())
        );
        let hooks = std::fs::read_to_string(format!("{PLUGIN}/hooks.json")).unwrap();
        let report = format!("{given} python3 {}", quoted(&format!("{PLUGIN}/report.py")));
        let mut hooks: serde_json::Value = serde_json::from_str(&hooks).unwrap();
        for groups in hooks["zeno"].as_object_mut().unwrap().values_mut() {
            for hook in groups.as_array_mut().unwrap() {
                let command = hook["command"].as_str().unwrap();
                let here = command.replace("python3 ./report.py", &report);
                assert_ne!(here, command, "a hook that does not run report.py");
                hook["command"] = here.into();
            }
        }
        std::fs::write(folder.join(".agents/hooks.json"), hooks.to_string()).unwrap();
        let line = format!("{given} {}", quoted(&format!("{PLUGIN}/statusline.sh")));
        settings["statusLine"] = serde_json::json!({ "command": line, "stack_with_default": true });
    }
    let saved = folder.join("session-settings.json");
    std::fs::write(&saved, settings.to_string()).unwrap();
    let model = std::env::var("ZENO_AGY_MODEL").unwrap_or_else(|_| MODEL.into());
    let command = format!(
        "agy --model {} --settings {}",
        quoted(&model),
        quoted(&saved.display().to_string())
    );
    (folder.display().to_string(), command)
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

/// Waits for Antigravity's composer, whose placeholder names its mode.
fn until_ready(control: &mut Control, pane: &str) {
    until_shown(control, pane, "its composer", |screen| screen.contains("mode: "));
}

fn until_shown(control: &mut Control, pane: &str, what: &str, shows: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + TURN;
    loop {
        let screen = read_text(control, pane, 0, 0).text;
        if shows(&screen) {
            return;
        }
        assert!(Instant::now() < deadline, "{pane}: Antigravity never showed {what}: {screen}");
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Gives Antigravity in `pane` its first prompt, past the grace a newly found agent is held idle
/// through.
fn prompt(control: &mut Control, input: &mut Input, pane: &str) {
    until_ready(control, pane);
    std::thread::sleep(Duration::from_secs(4));
    type_line(input, pane, FIRST_PROMPT);
}

#[test]
#[ignore = "reaches the network with the real Antigravity; run through ./dev --agy"]
fn agy_reads_working_then_idle_and_compacts_through_its_adapter_and_through_its_screen() {
    if !asked_for("Antigravity's adapter and screen still read working and idle") {
        return;
    }
    let daemon = agy_daemon("states");
    let mut events = daemon.connect();
    events.ask(subscribe_request());
    for (index, name) in PANES.into_iter().enumerate() {
        let (folder, command) = project(&daemon, name, name == "hooked");
        make_pane(&mut events, name, &folder, command, index == 0);
    }
    let mut input = Input::connect(daemon.socket_path());
    let mut control = daemon.connect();
    for name in PANES {
        prompt(&mut control, &mut input, name);
    }
    let watched = [Watched::HookedTurn, Watched::HooklessTurn];
    let settled = until_settled(&mut events, PANES, watched);
    for (name, seen) in PANES.into_iter().zip(&settled) {
        let summary: Vec<_> =
            seen.iter().map(|record| (record.agent_state(), record.state_source())).collect();
        eprintln!("agy: {name}: {summary:?}");
        assert_eq!(seen.last().and_then(|record| record.harness.clone()).as_deref(), Some("agy"));
    }
    // An agent whose screen no rule matches reads idle too, from its process.
    let screen = Some(proto::StateSource::Screen);
    let working = settled[1].iter().find(|pane| pane.agent_state() == proto::AgentState::Working);
    assert_eq!(working.map(proto::Pane::state_source), screen, "working was not read by a rule");
    let idle = settled[1].last();
    assert_eq!(idle.map(proto::Pane::state_source), screen, "idle was not read by a rule");

    let facts = |control: &mut Control, name: &str| record(&snapshot(control), name).facts.clone();
    let reported = until_turns(Duration::from_secs(20), "the hooked pane's context", || {
        facts(&mut control, "hooked").is_some_and(|facts| facts.context_used.is_some())
    });
    let hooked = facts(&mut control, "hooked");
    assert!(reported, "the hooked pane's context was never reported: {hooked:?}");
    assert!(facts(&mut control, "screen").is_none_or(|facts| facts.context_used.is_none()));

    let session = record(&snapshot(&mut control), "hooked").session.clone();
    assert!(session.is_some(), "the hooks reported no session");
    for name in PANES {
        let compact = proto::pane_request::Compact { pane: name.to_string(), ..Default::default() };
        let asked = control.ask(pane(proto::pane_request::Request::Compact(compact)));
        assert_eq!(asked.outcome(), proto::Outcome::Done, "{name}: {}", asked.answer.reason);
    }
    for name in PANES {
        until_shown(&mut control, name, "its compaction", |screen| {
            screen.contains("Conversation compacted")
        });
    }
    let said = until_turns(Duration::from_secs(20), "the hooks reporting the compaction", || {
        record(&snapshot(&mut control), "hooked")
            .context_change
            .as_ref()
            .is_some_and(|change| change.kind() == proto::ContextChangeKind::Compacted)
    });
    assert!(said, "the hooked pane never said it was compacted");
    assert_eq!(record(&snapshot(&mut control), "screen").context_change, None);
    assert_eq!(
        record(&snapshot(&mut control), "hooked").session,
        session,
        "a compaction's session"
    );
}

/// A message posted to an idle Antigravity is rung at its empty composer, and the model answers it.
/// It is told the path of `zeno`, since Antigravity runs commands in a login shell, whose profile
/// can put another one first.
#[test]
#[ignore = "reaches the network with the real Antigravity; run through ./dev --agy"]
fn a_message_posted_to_an_idle_agy_pane_is_rung_read_and_answered() {
    if !asked_for("an Antigravity pane is rung, reads and answers") {
        return;
    }
    let zeno = built_zeno();
    let daemon = agy_daemon("message");
    let mut control = daemon.connect();
    let (folder, command) = project(&daemon, "worker", true);
    make_pane(&mut control, "worker", &folder, command, true);
    until_ready(&mut control, "worker");

    let nonce = format!("a{}", std::process::id());
    let integrator = |arguments: &[&str]| as_integrator(&zeno, &daemon, arguments);
    assert!(integrator(&["msg", "join", "--name", "integrator"]).status.success());
    let body = format!(
        "Answer this message by running exactly: {} msg post --to integrator 'got {nonce}'. \
         Do nothing else.",
        zeno.display()
    );
    let posted = integrator(&["msg", "post", "--as", "integrator", "--to", "worker", &body]);
    assert!(posted.status.success(), "{}", String::from_utf8_lossy(&posted.stderr));

    let group = pair_group(&daemon, "integrator", "worker");
    let answered = until_turns(TURN, "the worker answering", || {
        log_of(&mut control, &group).iter().any(|line| line == &format!("worker: got {nonce}"))
    });
    let screen = read_text(&mut control, "worker", 0, 0).text;
    assert!(
        answered,
        "the worker never answered; the log holds {:?} and the worker shows:\n{screen}",
        log_of(&mut control, &group)
    );
}

/// Gives the Antigravity just resumed in the hooked pane `text`, and waits until it is in the
/// transcript of `session`, after the first turn's prompt. The pane's screen and record show the
/// session as soon as it is resumed, from before the restart; only the new process adds a turn.
fn takes_a_turn_in(session: &str, text: &str, daemon: &Daemon) {
    let mut control = daemon.connect();
    let started = until_turns(TURN, "the resumed Antigravity's own report", || {
        let pane = record(&snapshot(&mut control), "hooked").clone();
        pane.harness.as_deref() == Some("agy")
            && pane.agent_state() == proto::AgentState::Idle
            && pane.state_reported
    });
    assert!(started, "{}", read_text(&mut control, "hooked", 0, 0).text);
    std::thread::sleep(Duration::from_secs(4));
    type_line(&mut Input::connect(daemon.socket_path()), "hooked", text);
    let mut transcript = None;
    let continued = until_turns(TURN, "the turn in the session's transcript", || {
        transcript = current_pane(daemon, "hooked").session_transcript;
        transcript.as_ref().is_some_and(|transcript| {
            let turns = std::fs::read_to_string(&transcript.path).unwrap_or_default();
            transcript.session_id == session && turns.contains(FIRST_PROMPT) && turns.contains(text)
        })
    });
    let screen = read_text(&mut control, "hooked", 0, 0).text;
    assert!(
        continued,
        "no turn of {session} holds {text:?}; {transcript:?}, and the pane:\n{screen}"
    );
}

/// A session reported by the adapter comes back in the same conversation twice: restarted in its
/// pane, and then across a daemon restart.
#[test]
#[ignore = "reaches the network with the real Antigravity; run through ./dev --agy"]
fn an_agy_session_comes_back_resumed_after_a_pane_restart_and_a_daemon_restart() {
    if !asked_for("an Antigravity session comes back after a restart") {
        return;
    }
    let mut daemon = agy_daemon("restarts");
    let mut events = daemon.connect();
    events.ask(subscribe_request());
    let (folder, command) = project(&daemon, "hooked", true);
    make_pane(&mut events, "hooked", &folder, command, true);
    let mut input = Input::connect(daemon.socket_path());
    let mut control = daemon.connect();
    prompt(&mut control, &mut input, "hooked");
    until_settled(&mut events, ["hooked"], [Watched::HookedTurn]);
    let session = record(&snapshot(&mut control), "hooked").session.clone();
    let session = session.expect("the hooks reported the session");

    let restart = proto::pane_request::Restart { pane: "hooked".to_string(), ..Default::default() };
    let asked = control.ask(pane(proto::pane_request::Request::Restart(restart)));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "the pane restart: {}", asked.answer.reason);
    let restarted = restarted(&asked);
    eprintln!("agy: restarted in its pane: {restarted:?}");
    assert!(!restarted.killed, "Antigravity had to be killed: {restarted:?}");
    assert!(
        restarted.typed.starts_with("'agy' "),
        "not through agy_daemon's script: {restarted:?}"
    );
    assert!(restarted.typed.contains("'--settings'"), "{restarted:?}");
    assert!(restarted.typed.ends_with(&format!("'--conversation' '{session}'")), "{restarted:?}");
    takes_a_turn_in(&session, "Reply with the single word ok.", &daemon);

    let state = state_file(&daemon);
    until("the session to be saved", || written(&state).contains(&session), ());
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    let restored = until_restored(&mut control, 1);
    let command = record(&restored, "hooked").command.clone().unwrap_or_default();
    assert!(command.starts_with("agy "), "not through agy_daemon's script: {command}");
    assert!(command.ends_with(&format!(" --conversation {session}")), "{command}");
    takes_a_turn_in(&session, "Reply with the single word yes.", &daemon);
}
