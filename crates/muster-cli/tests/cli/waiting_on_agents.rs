//! Whether a caller can wait on an agent through the command it types, instead of polling.
//!
//! The real binary against a real window and daemon, for what `muster-seam/tests/seam/agent_states.rs`
//! cannot see from inside the process: that a watch's lines reach a pipe as they happen rather
//! than when the command exits, and that a wait's exit code is the one a script branches on
//! (kan a_2M9T8O6dL).
//!
//! The child's environment is cleared for the reason `driving_a_window.rs` gives: this suite runs
//! inside Muster, and an inherited `MUSTER_SOCKET` is the developer's own window.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};

use muster::proto::{OpenWindow, Request, Response, Startup, request, response};
use muster_harness::requests::until_deaf;
use muster_harness::{Daemon, PATIENCE, until, until_some};
use prost::Message;
use serde_json::{Value, json};

#[test]
fn a_caller_can_wait_on_an_agent_instead_of_polling() {
    let _turn = muster::testing::fresh_session();
    let mut open = a_window_onto_one_pane();

    let ran = muster(
        &open,
        &["pane", "wait", "--pane", &open.pane, "--until", "blocked", "--timeout", "1"],
    );
    assert_eq!(
        ran.status.code(),
        Some(5),
        "a plain shell is never blocked, so this wait has to run out and say so with 5: {}",
        String::from_utf8_lossy(&ran.stderr)
    );

    // The daemon decides a pane's state from what runs in it and what it paints, so every
    // gesture after this one needs an agent there to change it.
    open.daemon.run_agent(&open.pane);

    a_wait_on_a_context_never_said_says_so(&open);
    a_compaction_reaches_the_agent_through_the_window(&open);
    a_watch_prints_each_change_as_it_happens(&open);
    a_wait_exits_when_the_agent_finishes(&open);
    a_layout_watch_draws_again_when_the_arrangement_moves(&open);
    a_pane_just_made_can_be_waited_on(&open);
    a_pane_can_be_waited_on_by_its_name(&open);
    a_wait_on_an_agent_that_stops_reading_is_refused(&open);

    let ran = muster(&open, &["pane", "wait", "--pane", "p1nobody00", "--until", "idle"]);
    assert_eq!(
        ran.status.code(),
        Some(1),
        "a wait on a pane nobody holds can never end, and has to be refused rather than hang: {}",
        String::from_utf8_lossy(&ran.stderr)
    );

    a_daemon_that_stops_answering_is_heard_by_a_watch_and_ends_a_wait(&mut open);
}

/// A daemon that stops answering is a line on a watch, and ends a wait on its pane with exit 4.
///
/// Last, because it kills the daemon every gesture before it needs. 4 rather than 5: 5 tells a
/// script the agent is still going and waiting again is harmless, and while its daemon is stale
/// nobody can say what the agent is doing.
fn a_daemon_that_stops_answering_is_heard_by_a_watch_and_ends_a_wait(open: &mut Open) {
    let mut watch = spawned(open, &["--json", "window", "--watch"]);
    let lines = lines_of(&mut watch);
    let first = next_json(&lines, "the watch's first line, which is a pane as it stands");

    let wait = command(
        open,
        &["pane", "wait", "--pane", &open.pane, "--until", "blocked", "--timeout", "60"],
    )
    .stdout(Stdio::null())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap_or_else(|error| panic!("the muster binary could not be run: {error}"));
    until(
        "the window to hold the watch and the wait open",
        || muster::testing::watchers() == 2,
        || format!("{} watches are open", muster::testing::watchers()),
    );

    open.daemon.kill();
    // Past the rest of the panes as they stood, which are also on this daemon.
    let stale = loop {
        let line = next_json(&lines, "the watch to print the daemon going stale");
        if line.get("pane").is_none() {
            break line;
        }
    };
    assert!(
        stale["daemon"] == first["daemon"] && stale["state"] == json!("stale"),
        "a daemon that stopped answering has to be a line of its own, naming the daemon: {stale}"
    );

    let ended = wait.wait_with_output().expect("the wait was spawned by this test");
    let said = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(
        ended.status.code(),
        Some(4),
        "a wait whose daemon stopped answering exits {:?}, so a script cannot tell an agent still \
         working from one nobody can see: {said}",
        ended.status.code()
    );
    assert!(said.contains(&open.pane), "a wait that lost its daemon should name its pane: {said}");

    let _ = watch.kill();
    let _ = watch.wait();
}

/// `window --watch --json` writes a line per pane, then a line per change, while it is running.
fn a_watch_prints_each_change_as_it_happens(open: &Open) {
    let mut watch = spawned(open, &["--json", "window", "--watch"]);
    let lines = lines_of(&mut watch);

    let first = next_json(&lines, "the watch's first line, which is the pane as it stands");
    assert!(
        first["pane"] == json!(open.pane) && first["state_since_ms"].is_u64(),
        "a watch has to begin with each pane and since when it has been in its state: {first}"
    );
    assert!(
        first["label"].as_str().is_some_and(|label| !label.is_empty()),
        "a watch line says what to call its pane, as `muster window` does: {first}"
    );

    open.report("working");
    let working = next_json(&lines, "the watch to print the agent starting work");
    assert_eq!(
        (&working["pane"], &working["state"]),
        (&json!(open.pane), &json!("working")),
        "the line after the pane as it stood has to be the change that was made: {working}"
    );

    let _ = watch.kill();
    let _ = watch.wait();
    // Let go of before the next gesture counts watches, so the one it counts is its own.
    until(
        "the window to let go of the watch whose caller was killed",
        || muster::testing::watchers() == 0,
        || format!("{} watches are still open", muster::testing::watchers()),
    );
}

/// A wait on context on an agent that has never said its context still waits - a harness can
/// say it later - but says so as it begins, through the window as without one.
fn a_wait_on_a_context_never_said_says_so(open: &Open) {
    let ran =
        muster(open, &["pane", "wait", "--pane", &open.pane, "--context", "50", "--timeout", "1"]);
    let complaint = String::from_utf8_lossy(&ran.stderr);
    assert_eq!(ran.status.code(), Some(5), "{complaint}");
    assert!(
        complaint.contains(&format!("{} has not said how full its context is", open.pane)),
        "{complaint}"
    );
}

/// `pane compact` reaches the pane's daemon, which types the compaction at the agent's prompt.
fn a_compaction_reaches_the_agent_through_the_window(open: &Open) {
    let guarded =
        muster(open, &["pane", "compact", "--pane", &open.pane, "--expect-context", "99"]);
    let refused = String::from_utf8_lossy(&guarded.stderr);
    assert_eq!(guarded.status.code(), Some(1), "{refused}");
    assert!(refused.contains("guard context_generation"), "{refused}");
    let nothing = muster(
        open,
        &["pane", "compact", "--pane", &open.pane, "--operation", "never", "--cancel"],
    );
    assert_eq!(nothing.status.code(), Some(0), "{}", String::from_utf8_lossy(&nothing.stderr));
    assert_eq!(
        String::from_utf8_lossy(&nothing.stdout).trim(),
        "(nothing was queued under that operation)"
    );
    let ran = muster(open, &["pane", "compact", "--pane", &open.pane, "keep", "the", "notes"]);
    assert_eq!(ran.status.code(), Some(0), "{}", String::from_utf8_lossy(&ran.stderr));
    let heard = open.daemon.root().join("home/fake-agent-heard");
    until(
        "the agent to read the compaction",
        || {
            std::fs::read_to_string(&heard)
                .is_ok_and(|read| read.contains("/compact keep the notes"))
        },
        || std::fs::read_to_string(&heard).unwrap_or_default(),
    );
    // The agent records a line before painting its prompt again, and until the daemon has read
    // that paint the prompt still holds the compaction, which refuses the next gesture's send.
    wait_for_empty_prompt(open);
}

fn wait_for_empty_prompt(open: &Open) {
    let last_line = || {
        let read = muster(open, &["pane", "read", "--pane", &open.pane]);
        let text = String::from_utf8_lossy(&read.stdout);
        text.trim_end().lines().last().unwrap_or_default().to_string()
    };
    until(
        "the agent's prompt to be empty",
        || last_line() == "PROBE-PROMPT>",
        || format!("the pane's last line is {:?}", last_line()),
    );
}

/// `pane wait --until idle` blocks while the agent works, and exits 0 naming the pane when it stops.
fn a_wait_exits_when_the_agent_finishes(open: &Open) {
    open.report("working");
    let mut wait = spawned(
        open,
        &["pane", "wait", "--pane", &open.pane, "--until", "idle", "--timeout", "60"],
    );
    until(
        "the window to hold the wait open",
        || muster::testing::watchers() == 1,
        || format!("{} watches are open", muster::testing::watchers()),
    );

    open.report("idle");
    let lines = lines_of(&mut wait);
    let said = lines
        .recv_timeout(PATIENCE)
        .unwrap_or_else(|_| panic!("`muster pane wait` printed nothing after the agent finished"));
    let status = wait.wait().expect("the wait was spawned by this test");
    assert_eq!(
        status.code(),
        Some(0),
        "a wait that got what it asked for exits {:?}, so a script's `&&` never runs",
        status.code()
    );
    // `done`, not `idle`: nothing told this window it has focus, and `idle` is met by either.
    assert_eq!(
        said,
        format!("{}  done", open.pane),
        "a wait prints the pane that got there and the state it is in, and nothing else"
    );
}

/// An agent whose program stops reading gets nowhere until it reads again, so a wait for it to
/// ask for somebody ends refused with 1, saying why, as the window answers it; once it reads, it
/// is the agent it was.
fn a_wait_on_an_agent_that_stops_reading_is_refused(open: &Open) {
    let sent = muster(open, &["pane", "send", "--pane", &open.pane, "--enter", "deaf 600"]);
    assert_eq!(sent.status.code(), Some(0), "{}", String::from_utf8_lossy(&sent.stderr));
    until_deaf(&open.daemon, &open.pane);
    let wait = command(
        open,
        &["pane", "wait", "--pane", &open.pane, "--until", "blocked", "--timeout", "60"],
    )
    .stdout(Stdio::null())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap_or_else(|error| panic!("the muster binary could not be run: {error}"));
    let sent = muster(open, &["pane", "send", "--pane", &open.pane, "--enter", "are you there"]);
    assert_eq!(sent.status.code(), Some(0), "{}", String::from_utf8_lossy(&sent.stderr));
    let ended = wait.wait_with_output().expect("the wait was spawned by this test");
    let said = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(ended.status.code(), Some(1), "{said}");
    assert!(said.contains("is stuck") && said.contains("stopped reading its input"), "{said}");

    // A wait for it to read again is not refused, and ends once it does (kan a_2dmIFLTi2).
    let recovered = command(
        open,
        &["pane", "wait", "--pane", &open.pane, "--until", "reading", "--timeout", "60"],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap_or_else(|error| panic!("the muster binary could not be run: {error}"));
    until(
        "the window to hold the wait open",
        || muster::testing::watchers() == 1,
        || format!("{} watches are open", muster::testing::watchers()),
    );
    open.daemon.hear_again_unasked();
    let recovered = recovered.wait_with_output().expect("the wait was spawned by this test");
    let said = String::from_utf8_lossy(&recovered.stdout);
    assert_eq!(recovered.status.code(), Some(0), "{}", String::from_utf8_lossy(&recovered.stderr));
    assert!(said.starts_with(&open.pane) && !said.contains("stuck"), "{said}");
}

/// `window --watch --layout --json` prints the layout, then the layout again each time the
/// arrangement moves, and nothing for an agent changing state.
///
/// The negative is read off the order of the lines rather than timed: the state changes before
/// the split, so a drawing printed for it would be the next line, and the next line is the split.
fn a_layout_watch_draws_again_when_the_arrangement_moves(open: &Open) {
    let mut watch = spawned(open, &["--json", "window", "--watch", "--layout"]);
    let lines = lines_of(&mut watch);
    let panes = |drawn: &Value| drawn["panes"].as_array().map_or(0, Vec::len);

    let first = next_json(&lines, "the layout as it stands");
    assert_eq!(panes(&first), 1, "the layout begins as the window stands: {first}");
    assert!(first["panes"][0]["frame"].is_object(), "a drawing carries the layout: {first}");

    open.report("working");
    let made = muster(open, &["pane", "new", "--pane", &open.pane, "--down"]);
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let split = next_json(&lines, "the layout drawn again after a split");
    assert_eq!(
        panes(&split),
        2,
        "the next drawing after a state change and a split is the split, so the state change \
         drew nothing: {split}"
    );

    let _ = watch.kill();
    let _ = watch.wait();
    let closed = muster(
        open,
        &["pane", "close", "--pane", split["panes"][1]["pane"].as_str().unwrap_or_default()],
    );
    assert!(closed.status.success(), "{}", String::from_utf8_lossy(&closed.stderr));
}

/// A pane is waited on straight after it is made.
///
/// `muster pane wait --pane "$(muster pane new)"` is the line a script writes, and it asks about
/// the pane in the same instant `pane new` names it. The window holds the daemon's description of
/// a new pane before it answers the request that made it; a wait refusing the name would mean
/// that order had broken, and the caller would lose a race it cannot see.
fn a_pane_just_made_can_be_waited_on(open: &Open) {
    let made = muster(open, &["pane", "new", "--pane", &open.pane, "--down"]);
    let made = String::from_utf8_lossy(&made.stdout).trim().to_string();
    let every_state = "working,blocked,idle,done,unknown";
    let ran =
        muster(open, &["pane", "wait", "--pane", &made, "--until", every_state, "--timeout", "10"]);
    assert_eq!(
        ran.status.code(),
        Some(0),
        "a pane made a moment ago could not be waited on: {}",
        String::from_utf8_lossy(&ran.stderr)
    );
}

/// A wait names its pane the way every other `--pane` does, hidden or shown (kan a_2hIfsQHSz).
///
/// The name is one Claude Code's `/rename` gives a session, spaces and emoji included, since that
/// is a name an agent waiting on another is handed.
fn a_pane_can_be_waited_on_by_its_name(open: &Open) {
    let name = "🤖 1 session";
    let made = muster(open, &["pane", "new", "--hidden", "--name", name]);
    assert!(
        made.status.success(),
        "`muster pane new --hidden --name` failed: {}",
        String::from_utf8_lossy(&made.stderr)
    );
    let every_state = "working,blocked,idle,done,unknown";
    let wait = |when: &str| {
        let ran = muster(
            open,
            &["pane", "wait", "--pane", name, "--until", every_state, "--timeout", "10"],
        );
        assert_eq!(
            ran.status.code(),
            Some(0),
            "a pane {when} could not be waited on by its name: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
    };
    wait("hidden from every window");

    let shown = muster(open, &["pane", "show", "--pane", name]);
    assert!(
        shown.status.success(),
        "`muster pane show` by name failed: {}",
        String::from_utf8_lossy(&shown.stderr)
    );
    wait("shown in a tab");

    let closed = muster(open, &["pane", "close", "--pane", name]);
    assert!(
        closed.status.success(),
        "closing the pane by name failed: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
}

#[test]
fn a_launching_harness_does_not_answer_an_idle_wait_before_it_draws() {
    let _turn = muster::testing::fresh_session();
    let open = a_window_onto_one_pane();
    let agent = open.daemon.agent_path().with_file_name("codex");
    muster_harness::write_script(
        &agent,
        "printf 'LAUNCHING-CODEX\\n'\nIFS= read -r line\n\
         printf '\\033[2J\\033[H› \\n'\nwhile IFS= read -r line; do :; done\n",
    );
    let mut control = open.daemon.connect();
    muster_harness::requests::until_text(&mut control, &open.pane, "$");
    open.daemon.type_into(&open.pane, agent.to_str().unwrap());
    muster_harness::requests::until_text(&mut control, &open.pane, "LAUNCHING-CODEX");
    until(
        "the daemon to identify the launching Codex",
        || {
            muster_harness::requests::snapshot(&mut control)
                .panes
                .iter()
                .any(|pane| pane.pane == open.pane && pane.harness.as_deref() == Some("codex"))
        },
        String::new,
    );
    for no_window in [false, true] {
        let mut args =
            vec!["pane", "wait", "--pane", &open.pane, "--until", "idle", "--timeout", "4"];
        if no_window {
            args.push("--no-window");
        }
        let ran = muster(&open, &args);
        assert_eq!(ran.status.code(), Some(5), "{args:?}: {ran:?}");
        assert_eq!(open.state().as_deref(), Some("unknown"));
    }
    open.daemon.type_into(&open.pane, "draw");
    for no_window in [false, true] {
        let mut args =
            vec!["pane", "wait", "--pane", &open.pane, "--until", "idle", "--timeout", "10"];
        if no_window {
            args.push("--no-window");
        }
        let ran = muster(&open, &args);
        assert!(ran.status.success(), "{args:?}: {ran:?}");
    }
}

#[test]
fn a_covering_notice_is_named_in_window_and_wait_until_it_clears() {
    let _turn = muster::testing::fresh_session();
    let open = a_window_onto_one_pane();
    open.daemon.run_agent(&open.pane);
    until(
        "the window to see the agent idle",
        || open.state().is_some_and(|now| now == "idle" || now == "done"),
        || format!("the window says {} is {:?}", open.pane, open.state()),
    );
    wait_for_empty_prompt(&open);
    let mut watch = spawned(&open, &["--json", "window", "--watch"]);
    let lines = lines_of(&mut watch);
    let _ = next_json(&lines, "the initial pane");

    let sent = muster(&open, &["pane", "send", "--pane", &open.pane, "menu", "--enter"]);
    assert!(sent.status.success(), "{}", String::from_utf8_lossy(&sent.stderr));
    let covered = next_json(&lines, "the menu covering an otherwise idle prompt");
    let description = "a menu opened from its prompt";
    assert_eq!(covered["prompt_covered_by"], description, "{covered}");
    for no_window in [false, true] {
        for verb in
            [vec!["window"], vec!["pane", "wait", "--pane", &open.pane, "--until", "idle,done"]]
        {
            let mut args = verb.clone();
            if no_window {
                args.push("--no-window");
            }
            let ran = muster(&open, &args);
            assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
            let text = String::from_utf8_lossy(&ran.stdout);
            assert!(text.contains(description), "{args:?}: {text}");
            args.push("--json");
            let ran = muster(&open, &args);
            let json: Value = serde_json::from_slice(&ran.stdout).unwrap();
            let pane = if verb[0] == "window" { &json["panes"][0] } else { &json };
            assert_eq!(pane["prompt_covered_by"], description, "{args:?}: {json}");
        }
    }
    let sent = muster(&open, &["pane", "send", "--pane", &open.pane, "nomenu", "--enter"]);
    assert!(sent.status.success());
    let cleared = next_json(&lines, "the prompt becoming readable without changing state");
    assert!(cleared["prompt_covered_by"].is_null(), "{cleared}");
    let _ = watch.kill();
    let _ = watch.wait();
}

#[test]
fn pane_wait_follows_osc_7501_on_plain_panes_and_keeps_detector_state_for_agents() {
    let _turn = muster::testing::fresh_session();
    let open = a_window_onto_one_pane();

    // Non-agent pane: a wrapped command reporting OSC 7501 working -> done wakes a live wait,
    // and persistent outcomes (done, error) answer both windowed and windowless waits.
    let wrapped = "printf '\\033]7501;state=working:app=cargo\\007'; read release; \
                   printf '\\033]7501;state=done:app=cargo\\007'";
    let sent = muster(&open, &["pane", "send", "--pane", &open.pane, wrapped, "--enter"]);
    assert!(sent.status.success(), "{}", String::from_utf8_lossy(&sent.stderr));
    wait_display_state(&open, "working");
    for no_window in [false, true] {
        let ran = run_wait(&open, &["--until", "done,error", "--timeout", "1"], no_window, false);
        assert_eq!(ran.status.code(), Some(5), "working must not satisfy done,error");
    }

    let waiting = spawned(
        &open,
        &["pane", "wait", "--pane", &open.pane, "--until", "done,error", "--timeout", "15"],
    );
    until(
        "the window to hold the OSC 7501 wait open",
        || muster::testing::watchers() == 1,
        || format!("{} watches are open", muster::testing::watchers()),
    );
    let release = muster(&open, &["pane", "send", "--pane", &open.pane, "--enter", "go"]);
    assert!(release.status.success(), "{}", String::from_utf8_lossy(&release.stderr));
    let waited = waiting.wait_with_output().unwrap();
    assert!(waited.status.success(), "{}", String::from_utf8_lossy(&waited.stderr));
    assert_eq!(String::from_utf8_lossy(&waited.stdout).trim(), format!("{}  done", open.pane));

    for expected in ["done", "error"] {
        send_osc7501(&open, &format!("state={expected}:app=cargo"));
        wait_display_state(&open, expected);
        for no_window in [false, true] {
            let text =
                run_wait(&open, &["--until", "done,error", "--timeout", "10"], no_window, false);
            assert!(text.status.success(), "{}", String::from_utf8_lossy(&text.stderr));
            assert_eq!(
                String::from_utf8_lossy(&text.stdout).trim(),
                format!("{}  {expected}", open.pane)
            );
            let raw =
                run_wait(&open, &["--until", "done,error", "--timeout", "10"], no_window, true);
            assert!(raw.status.success(), "{}", String::from_utf8_lossy(&raw.stderr));
            let json: Value = serde_json::from_slice(&raw.stdout).unwrap();
            assert_eq!(json["state"], expected, "{json}");
        }
    }

    // Recognized agent pane with `trust_osc_7501 = true`: OSC 7501 sets displayed state only,
    // so `pane wait` still follows detector state (`unknown`) and must not return on `done,error`.
    enable_trust_osc_7501(&open.daemon);
    // By path, as every test runs the fake agent: a bare `claude` is whatever the PATH holds,
    // which is the real Claude Code on a developer's machine and nothing on a CI runner.
    let agent = open.daemon.agent_path();
    let sent = muster(
        &open,
        &["pane", "send", "--pane", &open.pane, &agent.display().to_string(), "--enter"],
    );
    assert!(sent.status.success(), "{}", String::from_utf8_lossy(&sent.stderr));
    let mut control = open.daemon.connect();
    muster_harness::requests::until_text(&mut control, &open.pane, "PROBE-STATE:");
    until(
        "agent recognized under process-only state",
        || {
            pane_json(&open).is_some_and(|pane| {
                pane["label"].as_str().is_some_and(|label| label.contains("claude"))
                    && pane["state"] == "unknown"
                    && pane["state_source"] == "process"
            })
        },
        || format!("{:?}", pane_json(&open)),
    );
    // Through `working` first, since the plain pane above left the display at `error`.
    for state in ["working", "error"] {
        let status = format!("program-status state={state}");
        let sent = muster(&open, &["pane", "send", "--pane", &open.pane, &status, "--enter"]);
        assert!(sent.status.success(), "{}", String::from_utf8_lossy(&sent.stderr));
        wait_display_state(&open, state);
    }
    for no_window in [false, true] {
        let ran = run_wait(&open, &["--until", "done,error", "--timeout", "1"], no_window, false);
        assert_eq!(
            ran.status.code(),
            Some(5),
            "trusted OSC 7501 on a recognized agent pane must not satisfy pane wait: {}",
            String::from_utf8_lossy(&ran.stdout)
        );
    }
}

#[test]
fn pane_wait_follows_a_plain_panes_command_from_shell_integration() {
    let _turn = muster::testing::fresh_session();
    let daemon = Daemon::start_detecting();
    // Told to both: the window shows the pane before it sends its settings, and what it sends
    // replaces what the daemon was told.
    command_done_after_seconds(&daemon, 0);
    let config = daemon.muster_config_with("[shell]\ncommand_done_after_seconds = 0");
    let open = a_window_onto(daemon, &config);

    let command = "printf '\\033]133;C;cmdline_url=cargo%%20test\\007'; read release; \
                   printf '\\033]133;D;0\\007'";
    let sent = muster(&open, &["pane", "send", "--pane", &open.pane, command, "--enter"]);
    assert!(sent.status.success(), "{}", String::from_utf8_lossy(&sent.stderr));
    wait_display_state(&open, "working");
    let pane = pane_json(&open).unwrap();
    assert_eq!(pane["display_state_source"], "osc133", "{pane}");

    let waiting = spawned(
        &open,
        &["pane", "wait", "--pane", &open.pane, "--until", "done,error", "--timeout", "15"],
    );
    until(
        "the window to hold the command's wait open",
        || muster::testing::watchers() == 1,
        || format!("{} watches are open", muster::testing::watchers()),
    );
    let release = muster(&open, &["pane", "send", "--pane", &open.pane, "--enter", "go"]);
    assert!(release.status.success(), "{}", String::from_utf8_lossy(&release.stderr));
    let waited = waiting.wait_with_output().unwrap();
    assert!(waited.status.success(), "{}", String::from_utf8_lossy(&waited.stderr));
    assert_eq!(String::from_utf8_lossy(&waited.stdout).trim(), format!("{}  done", open.pane));
    let pane = pane_json(&open).unwrap();
    assert_eq!(pane["display_state_source"], "osc133", "{pane}");
    for no_window in [false, true] {
        let raw = run_wait(&open, &["--until", "done", "--timeout", "10"], no_window, true);
        assert!(raw.status.success(), "{}", String::from_utf8_lossy(&raw.stderr));
        let json: Value = serde_json::from_slice(&raw.stdout).unwrap();
        assert_eq!(json["state"], "done", "{json}");
    }
}

/// What `[shell] command_done_after_seconds` sets, told to the daemon directly.
fn command_done_after_seconds(daemon: &Daemon, seconds: u32) {
    use muster_daemon_proto as proto;
    let shell =
        proto::Shell { command_done_after_seconds: Some(seconds), ..proto::Shell::default() };
    let mut control = daemon.connect();
    let set = muster_harness::requests::session(proto::session_request::Request::SetShell(
        proto::SetShell { shell: Some(shell) },
    ));
    assert_eq!(control.ask(set).outcome(), proto::Outcome::Done);
}

fn send_osc7501(open: &Open, payload: &str) {
    let command = format!("printf '\\033]7501;{payload}\\007'");
    let sent = muster(open, &["pane", "send", "--pane", &open.pane, &command, "--enter"]);
    assert!(sent.status.success(), "{}", String::from_utf8_lossy(&sent.stderr));
}

fn pane_json(open: &Open) -> Option<Value> {
    let ran = muster(open, &["--json", "window"]);
    let window: Value = serde_json::from_slice(&ran.stdout).ok()?;
    window["panes"].as_array()?.iter().find(|pane| pane["pane"] == json!(open.pane)).cloned()
}

fn wait_display_state(open: &Open, wanted: &str) {
    until(
        &format!("display_state to become {wanted}"),
        || pane_json(open).is_some_and(|pane| pane["display_state"] == wanted),
        || format!("{:?}", pane_json(open)),
    );
}

fn run_wait(open: &Open, extra: &[&str], no_window: bool, json_mode: bool) -> Output {
    let mut args = vec!["pane", "wait", "--pane", &open.pane];
    args.extend_from_slice(extra);
    if no_window {
        args.push("--no-window");
    }
    if json_mode {
        args.push("--json");
    }
    muster(open, &args)
}

fn enable_trust_osc_7501(daemon: &Daemon) {
    use muster_daemon_proto as proto;
    let manifest_path = daemon.root().join("home/.muster/agent-detection/claude.toml");
    let manifest = std::fs::read_to_string(&manifest_path).unwrap();
    let updated = format!(
        "trust_osc_7501 = true\n{}",
        manifest
            .replace("min_engine_version = 20", "min_engine_version = 22")
            .replace("probe-state:idle", "no idle marker")
            .replace("^PROBE-PROMPT>", "^no idle prompt>")
    );
    std::fs::write(&manifest_path, updated).unwrap();
    let mut control = daemon.connect();
    let send = muster_harness::requests::session(proto::session_request::Request::SendManifests(
        proto::SendManifests { engine: 0, manifests: Vec::new() },
    ));
    let outcome = control.ask(send).outcome();
    assert!(matches!(outcome, proto::Outcome::Done | proto::Outcome::AlreadySo), "{outcome:?}");
}

struct Open {
    daemon: Daemon,
    socket: String,
    pane: String,
}

impl Open {
    /// Tells the fake agent in the pane what to paint, through `muster pane send` as another
    /// agent would, and waits until the window says the pane is in that state.
    ///
    /// Waited for here rather than left to the gesture, because the daemon takes a moment to
    /// read a new screen, and a wait spawned in that moment would see the state before. An
    /// agent told to go idle after working is `done` to the window, which is Muster's name for
    /// an idle agent nobody has looked at since, so either answers that.
    fn report(&self, state: &str) {
        let sent = muster(self, &["pane", "send", "--pane", &self.pane, state, "--enter"]);
        assert!(
            sent.status.success(),
            "`muster pane send` could not tell the agent to be {state}: {}",
            String::from_utf8_lossy(&sent.stderr)
        );
        until(
            &format!("the window to say {} is {state}", self.pane),
            || self.state().is_some_and(|now| now == state || (state == "idle" && now == "done")),
            || format!("the window says {} is {:?}", self.pane, self.state()),
        );
    }

    /// The pane's state as `muster window` says it.
    fn state(&self) -> Option<String> {
        let ran = muster(self, &["--json", "window"]);
        let window: Value = serde_json::from_slice(&ran.stdout).ok()?;
        let pane =
            window["panes"].as_array()?.iter().find(|pane| pane["pane"] == json!(self.pane))?;
        Some(pane["state"].as_str()?.to_string())
    }
}

/// A window onto an empty daemon, which asks it for a first tab: that tab's pane is the one
/// this test waits on.
fn a_window_onto_one_pane() -> Open {
    let daemon = Daemon::start_detecting();
    let config = daemon.muster_config();
    a_window_onto(daemon, &config)
}

/// [`a_window_onto_one_pane`], for a daemon already started and a window reading `config`.
fn a_window_onto(daemon: Daemon, config: &Path) -> Open {
    let socket = daemon.root().join("command.sock").to_string_lossy().into_owned();
    accepted(&dispatch(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        command_socket_path: socket.clone(),
        ..Startup::default()
    })));
    accepted(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));

    let mut open = Open { daemon, socket, pane: String::new() };
    open.pane = until_some("the window to describe the pane the daemon holds", || {
        let ran = muster(&open, &["--json", "window"]);
        let window: Value = serde_json::from_slice(&ran.stdout).ok()?;
        Some(window["panes"].get(0)?["pane"].as_str()?.to_string())
    });
    open
}

fn command(open: &Open, argv: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_muster"));
    command
        .args(argv)
        .env_clear()
        .env("MUSTER_SOCKET", &open.socket)
        .env("MUSTER_DAEMON_SOCKET", open.daemon.socket_path());
    command
}

fn muster(open: &Open, argv: &[&str]) -> Output {
    command(open, argv)
        .output()
        .unwrap_or_else(|error| panic!("the muster binary could not be run: {error}"))
}

fn spawned(open: &Open, argv: &[&str]) -> Child {
    command(open, argv)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|error| panic!("the muster binary could not be run: {error}"))
}

/// A child's stdout, a line at a time as it is written.
fn lines_of(child: &mut Child) -> Receiver<String> {
    let stdout = child.stdout.take().expect("stdout was asked to be piped");
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    lines
}

fn next_json(lines: &Receiver<String>, what: &str) -> Value {
    let line = lines.recv_timeout(PATIENCE).unwrap_or_else(|_| {
        panic!("timed out waiting for {what}: nothing reached the pipe, so a reader acting on each line hears nothing")
    });
    serde_json::from_str(&line)
        .unwrap_or_else(|error| panic!("a watch line under --json is not JSON ({error}): {line:?}"))
}

fn dispatch(payload: request::Payload) -> Response {
    let reply = muster::dispatch(&Request::new(payload).encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

fn accepted(response: &Response) {
    if let Some(response::Payload::Failure(failure)) = &response.payload {
        panic!("the core refused: {}", failure.reason);
    }
}
