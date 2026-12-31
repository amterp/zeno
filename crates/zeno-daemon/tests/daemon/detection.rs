//! Agent detection in the daemon (MIP-3 section 8, Fencil: daemon-agent-detection-and-reports):
//! which agent each pane runs and what state
//! it is in, published on the pane's record.
//!
//! The first test is the herdr probe's `detection` scenario (recorded in
//! `corpus/herdr-0.8.0/detection/`), run against this daemon: the same fake agent, the same
//! override manifest, the same four states with and without a viewer. It is the check that
//! moving detection out of herdr kept what herdr did.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::support::*;
use proto::input_event::{self, Input as Event};
use proto::stream_message::Message as Streamed;
use zeno_harness::Input;

const FAKE_AGENT: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../zeno-harness/fake-agent/screen-agent");
/// The fake agent's manifest under `claude`, the id these tests run it as.
fn probe_manifest() -> &'static str {
    static MANIFEST: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| zeno_harness::fake_agent_manifest("claude"));
    &MANIFEST
}

/// How long herdr v0.8.0 took to settle each state in the probe's run
/// (`corpus/herdr-0.8.0/detection/FACTS.json`), with no viewer and with one.
const HERDR_UNVIEWED: [f64; 4] = [2.09, 0.78, 0.26, 0.26];
const HERDR_VIEWED: [f64; 4] = [0.26, 0.52, 0.26, 0.26];

/// How long a settle may take. The first of a run includes the three seconds of grace a newly
/// recognised agent gets, as herdr's did.
const SETTLE_LIMIT: Duration = zeno_harness::PATIENCE;

/// Time for the daemon to read a pane's screen again, and for a dialog on it to count as there.
const DIALOG_READ_AGAIN: Duration = Duration::from_millis(300);

/// Not quite the 5 s after which a key that changed nothing at a dialog counts as lost.
const SHORT_OF_A_LOST_KEY: Duration = Duration::from_secs(4);

/// A zeno home of the test's own, holding detection overrides and the fake agent under
/// whatever names it is to answer to. Gone when the test is.
struct Home(PathBuf);

impl Home {
    fn new(test: &str, overrides: &[(&str, &str)], agents: &[&str]) -> Home {
        let home =
            std::env::temp_dir().join(format!("zeno-detection-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let detection = home.join("agent-detection");
        std::fs::create_dir_all(&detection).unwrap();
        for (file, text) in overrides {
            std::fs::write(detection.join(file), text).unwrap();
        }
        std::fs::create_dir_all(home.join("bin")).unwrap();
        for agent in agents {
            let path = home.join("bin").join(agent);
            std::os::unix::fs::symlink(FAKE_AGENT, &path).unwrap();
        }
        Home(home)
    }

    fn agent(&self, name: &str) -> PathBuf {
        self.0.join("bin").join(name)
    }

    fn overrides(&self) -> PathBuf {
        self.0.join("agent-detection")
    }

    fn daemon(&self) -> Daemon {
        self.daemon_with(&[])
    }

    fn daemon_with(&self, environment: &[(&str, &str)]) -> Daemon {
        let mut environment = environment.to_vec();
        environment.push(("ZENO_HOME", self.0.to_str().unwrap()));
        daemon_with(&environment)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A pane at its shell, running the fake agent as a job the shell started.
fn run_agent(control: &mut Control, input: &mut Input, pane: &str, agent: &Path) {
    let create = proto::pane_request::Create {
        grid: Some(proto::Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 }),
        ..create(pane, in_new_tab(&format!("t-{pane}")))
    };
    make(control, create);
    until_text(control, pane, "$");
    type_line(input, pane, &agent.display().to_string());
}

fn type_line(input: &mut Input, pane: &str, text: &str) {
    input.send(
        pane,
        Event::Send(input_event::Send {
            text: text.to_string(),
            enter: true,
            ..Default::default()
        }),
    );
}

fn record(control: &mut Control, pane: &str) -> proto::Pane {
    snapshot(control)
        .panes
        .into_iter()
        .find(|record| record.pane == pane)
        .unwrap_or_else(|| panic!("no pane {pane}"))
}

/// The pane's agent and state, as the daemon publishes them.
fn detected(control: &mut Control, pane: &str) -> (Option<String>, proto::AgentState) {
    let record = record(control, pane);
    let state = record.agent_state();
    (record.harness, state)
}

/// Fails saying what the pane was instead, whether that came from a report, its facts, and its
/// screen: a test waits for the same state several times, and a pending wait in the facts or a
/// report still counting is what tells those apart. The screen is for the wait that never sees
/// an agent at all, which under a loaded gate has been the one nothing else explained.
pub(super) fn until_detected(
    control: &mut Control,
    pane: &str,
    agent: Option<&str>,
    state: proto::AgentState,
) {
    let want = (agent.map(str::to_string), state);
    let last = std::cell::RefCell::new(None);
    let control = std::cell::RefCell::new(control);
    until(
        &format!("{pane} to be {agent:?} {state:?}"),
        || {
            let record = record(&mut control.borrow_mut(), pane);
            let reached = (record.harness.clone(), record.agent_state()) == want;
            *last.borrow_mut() = Some(record);
            reached
        },
        || match last.borrow().as_ref() {
            Some(record) => format!(
                "it was {:?} {:?}, reported: {}, facts: {:?}, {}\n{}",
                record.harness,
                record.agent_state(),
                record.state_reported,
                record.facts,
                screen_text(&mut control.borrow_mut(), pane),
                zeno_harness::descendant_process_states()
            ),
            None => {
                format!("the daemon was never asked\n{}", zeno_harness::descendant_process_states())
            }
        },
    );
}

/// Types a command to the fake agent and times how long the daemon takes to agree.
fn settle(
    control: &mut Control,
    input: &mut Input,
    command: &str,
    want: proto::AgentState,
) -> Duration {
    type_line(input, "p1", command);
    let started = Instant::now();
    while started.elapsed() < SETTLE_LIMIT {
        if detected(control, "p1").1 == want {
            return started.elapsed();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "{command} did not settle as {want:?} within {SETTLE_LIMIT:?}\n{}\n{}",
        screen_text(control, "p1"),
        zeno_harness::descendant_process_states()
    );
}

const CYCLE: [(&str, proto::AgentState); 4] = [
    ("working", proto::AgentState::Working),
    ("idle", proto::AgentState::Idle),
    ("blocked", proto::AgentState::Blocked),
    ("idle", proto::AgentState::Idle),
];

/// A bridge drawing the pane, reading and crediting everything, until it is dropped.
struct Viewer {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Viewer {
    fn attach(daemon: &Daemon, pane: &str) -> Viewer {
        let mut stream = attached(daemon, pane, false);
        let first = stream.next_within(zeno_harness::PATIENCE);
        assert!(matches!(first, Some(Some(Streamed::Attached(_)))), "attaching: {first:?}");
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !stopping.load(Ordering::Relaxed) {
                match stream.next_within(Duration::from_millis(50)) {
                    Some(Some(Streamed::Output(bytes))) => stream.credit(bytes.len() as u64),
                    Some(None) => return,
                    _ => {}
                }
            }
        });
        Viewer { stop, thread: Some(thread) }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn the_herdr_probe_detection_scenario_settles_with_and_without_a_viewer() {
    let home = Home::new("probe", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));

    // Recognised by its name, and read by the override: its idle marker is the override's.
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);

    let unviewed: Vec<Duration> = CYCLE
        .iter()
        .map(|&(command, want)| settle(&mut control, &mut input, command, want))
        .collect();
    let bridge = Viewer::attach(&daemon, "p1");
    let viewed: Vec<Duration> = CYCLE
        .iter()
        .map(|&(command, want)| settle(&mut control, &mut input, command, want))
        .collect();
    drop(bridge);

    let seconds = |settled: &[Duration]| -> Vec<String> {
        settled.iter().map(|elapsed| format!("{:.2}", elapsed.as_secs_f64())).collect()
    };
    println!("settled with no viewer: {:?} (herdr: {HERDR_UNVIEWED:?})", seconds(&unviewed));
    println!("settled with a viewer:  {:?} (herdr: {HERDR_VIEWED:?})", seconds(&viewed));
}

#[test]
fn a_fake_agent_held_in_the_background_fails_before_painting() {
    let daemon = Daemon::start_detecting();
    let launch = daemon.root().join("launch-background-agent");
    // Keep the shell in the foreground. Ignoring SIGTTIN makes a premature read fail,
    // so the test can observe the child exit.
    std::fs::write(
        &launch,
        "set -m\n(trap '' TTIN; exec \"$1\" </dev/tty) &\nwait \"$!\"\n\
         printf '\\nbackground agent exited %s\\n' \"$?\"\nIFS= read -r release\n",
    )
    .unwrap();
    let mut control = daemon.connect();
    make(
        &mut control,
        proto::pane_request::Create {
            command: Some(format!(
                "exec /bin/dash '{}' '{}'",
                launch.display(),
                daemon.agent_path().display()
            )),
            ..create("p1", in_new_tab("t1"))
        },
    );
    let screen = until_text(&mut control, "p1", "background agent exited");
    assert!(screen.contains("timed out waiting for the terminal foreground"), "{screen}");
    assert!(screen.contains("background agent exited 1"), "{screen}");
    assert!(!screen.contains("PROBE-PROMPT>"), "{screen}");
}

/// An agent's first state is what its screen reads, never an idle from before the screen counted.
/// Claude Code opens on its folder-trust dialog, and Codex given a first prompt opens at work:
/// `zeno pane wait --until idle,blocked` straight after starting either would have returned
/// that idle, and whatever it was waiting to send would land in the dialog or the turn.
#[test]
fn an_agent_that_opens_blocked_or_working_is_never_idle_first() {
    for (argument, opens) in
        [("dialog", proto::AgentState::Blocked), ("working", proto::AgentState::Working)]
    {
        let seen = states_from_the_first_frame(argument, opens);
        let claude = |state| (Some("claude".to_string()), state);
        assert_eq!(seen.last(), Some(&claude(opens)), "{argument}: {seen:?}");
        assert!(
            !seen.contains(&claude(proto::AgentState::Idle)),
            "{argument}, idle first: {seen:?}"
        );
    }
}

#[test]
fn claude_is_identified_and_blocked_at_its_startup_bypass_warning() {
    let home = Home::new("claude-bypass-warning", &[], &[]);
    let claude = home.agent("claude");
    zeno_harness::write_local_script(
        &claude,
        "cat <<'SCREEN'\n\
         ────────────────────────────────────\n\
         WARNING: Claude Code running in Bypass Permissions mode\n\
         \n\
         ❯ No, exit\n\
         Yes, I accept\n\
         \n\
         enter to confirm · n to cancel\n\
         SCREEN\n\
         read -r answer\n",
    );
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &claude);
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Blocked);
}

/// Every agent and state the pane is published with, from starting the fake agent with
/// `argument` until it reads `opens`.
fn states_from_the_first_frame(
    argument: &str,
    opens: proto::AgentState,
) -> Vec<(Option<String>, proto::AgentState)> {
    let home =
        Home::new(&format!("opens-{argument}"), &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    make(&mut control, create("p1", in_new_tab("t-p1")));
    until_text(&mut control, "p1", "$");
    expect(&mut control, subscribe_request(), proto::Outcome::Done);
    type_line(&mut input, "p1", &format!("{} {argument}", home.agent("claude").display()));

    let mut seen = Vec::new();
    events_until(&mut control, "the agent to read as it opened", |events| {
        seen = events
            .iter()
            .filter_map(|event| match &event.event {
                Some(proto::event::Event::PaneChanged(changed)) => changed.pane.as_ref(),
                _ => None,
            })
            .map(|record| (record.harness.clone(), record.agent_state()))
            .collect();
        seen.last() == Some(&(Some("claude".to_string()), opens))
    });
    seen
}

const SPRITE: &str = r#"
id = "sprite"
version = "1.0.0"
min_engine_version = 1

[[rules]]
id = "working"
state = "working"
priority = 10
region = "whole_recent"
contains = ["probe-state:working"]
"#;

#[test]
fn an_agent_whose_app_manifest_is_withdrawn_is_published_as_no_agent() {
    let home = Home::new("withdrawn", &[], &["sprite"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    let send = |manifests| {
        session(proto::session_request::Request::SendManifests(proto::SendManifests {
            engine: 0,
            manifests,
        }))
    };
    expect(
        &mut control,
        send(vec![proto::Manifest { agent: "sprite".into(), toml: SPRITE.into() }]),
        proto::Outcome::Done,
    );
    run_agent(&mut control, &mut input, "p1", &home.agent("sprite"));
    until_detected(&mut control, "p1", Some("sprite"), proto::AgentState::Idle);
    settle(&mut control, &mut input, "working", proto::AgentState::Working);

    expect(&mut control, send(Vec::new()), proto::Outcome::Done);
    until_detected(&mut control, "p1", None, proto::AgentState::Unknown);
}

/// An override saved while the daemon runs applies without the app connecting again: an agent
/// nothing named is detected once a manifest naming it is written, and is no agent once it is
/// removed.
#[test]
fn an_override_saved_while_the_daemon_runs_applies() {
    let home = Home::new("saved", &[], &["sprite"]);
    let daemon = daemon_with(&[
        ("ZENO_HOME", home.0.to_str().unwrap()),
        ("ZENO_DAEMON_OVERRIDES_LOOK_MS", "100"),
    ]);
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("sprite"));

    std::fs::write(home.overrides().join("sprite.toml"), SPRITE).unwrap();
    until_detected(&mut control, "p1", Some("sprite"), proto::AgentState::Idle);

    std::fs::remove_file(home.overrides().join("sprite.toml")).unwrap();
    until_detected(&mut control, "p1", None, proto::AgentState::Unknown);
}

/// A harness that keeps a copy of its adapter is listed with the adapter's revision, which a
/// window compares its last check of that copy with: a digest of every file in the directory,
/// read again when any of them changes, a file the loader never reads included. A harness that
/// keeps no copy is listed with none.
#[test]
fn a_harness_that_keeps_a_copy_of_its_adapter_is_listed_with_its_revision() {
    let daemon = Daemon::start_detecting_laid_out(
        "sprocket",
        zeno_harness::Layout::Directory { adapter: true },
        &[("ZENO_DAEMON_OVERRIDES_LOOK_MS", "50")],
    );
    let mut control = daemon.connect();
    let directory = daemon.root().join("home/.zeno/harnesses/sprocket");
    let mut revision = || adapter_revision(&mut control, "sprocket");
    assert_eq!(until_some("sprocket to be listed", &mut revision), "", "it keeps no copy");

    for helper in ["differs", "refresh"] {
        zeno_harness::write_local_script(&directory.join("helpers").join(helper), "exit 0\n");
    }
    let adapter = directory.join("adapter.toml");
    let helped = std::fs::read_to_string(&adapter).unwrap()
        + "\n[helpers]\ndiffers = \"{dir}/helpers/differs\"\nrefresh = \"{dir}/helpers/refresh\"\n";
    std::fs::write(&adapter, helped).unwrap();
    let first = until_some("a revision", || revision().filter(|revision| !revision.is_empty()));
    assert_eq!(first, zeno_adapters::directory::revision(&directory).unwrap());

    std::fs::create_dir_all(directory.join("plugin")).unwrap();
    std::fs::write(directory.join("plugin/hooks.json"), "{}").unwrap();
    let second = until_some("a revision with the hooks in it", || {
        revision().filter(|revision| *revision != first)
    });
    assert_eq!(second, zeno_adapters::directory::revision(&directory).unwrap());
}

/// The revision the daemon lists for `harness`'s adapter, once it lists the harness.
fn adapter_revision(control: &mut Control, harness: &str) -> Option<String> {
    let asked = expect(
        control,
        session(proto::session_request::Request::ReadHarnesses(
            proto::session_request::ReadHarnesses {},
        )),
        proto::Outcome::Done,
    );
    let Some(proto::answer::Detail::Harnesses(harnesses)) = asked.answer.detail else {
        panic!("ReadHarnesses answered {:?}", asked.answer);
    };
    let listed = harnesses.manifests.into_iter().find(|manifest| manifest.id == harness)?;
    Some(listed.adapter_revision)
}

/// Loading manifests reads the override directory, which can sit on a mount that hangs. A debug
/// daemon's load hold stands in for one, since the loader refuses any file that would hang it.
#[test]
fn a_manifest_load_that_hangs_holds_up_no_other_request() {
    let home = Home::new("hung", &[], &[]);
    let hold = home.0.join("hold");
    let daemon = home.daemon_with(&[("ZENO_DAEMON_DETECT_HOLD", hold.to_str().unwrap())]);
    until(
        "the daemon's first manifest load",
        || written(&daemon.root().join("daemon.log")).contains("daemon.detect.loaded"),
        (),
    );
    std::fs::write(&hold, "").unwrap();

    let mut sending = daemon.connect();
    sending.send(session(proto::session_request::Request::SendManifests(
        proto::SendManifests::default(),
    )));
    until(
        "the manifest load to hang",
        || written(&daemon.root().join("daemon.log")).contains("daemon.detect.held"),
        (),
    );
    let (answered, answer) = std::sync::mpsc::channel();
    let socket = daemon.socket_path().to_path_buf();
    std::thread::spawn(move || {
        let mut control = Control::connect(&socket);
        let _ = answered.send(snapshot(&mut control));
    });
    // Less than the 30 s after which the daemon lets the load go by itself.
    let took = answer.recv_timeout(Duration::from_secs(20));
    std::fs::remove_file(&hold).unwrap();
    assert!(took.is_ok(), "a snapshot waited on a manifest load that hangs");
}

#[test]
fn manifests_sent_at_connect_leave_an_unchanged_agents_state_alone() {
    let home = Home::new("connect", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);
    settle(&mut control, &mut input, "working", proto::AgentState::Working);

    expect(&mut control, subscribe_request(), proto::Outcome::Done);
    // What an app sends when it connects: its claude, which the override shadows, and a newer
    // codex, which changes only codex.
    let codex = "id = \"codex\"\nversion = \"9999.1.1.1\"\nmin_engine_version = 1\n\n\
                 [[rules]]\nid = \"busy\"\nstate = \"working\"\ncontains = [\"thinking\"]\n";
    let claude = include_str!("../../../../extras/harnesses/claude/manifest.toml");
    let manifest = |agent: &str, toml: &str| proto::Manifest {
        agent: agent.to_string(),
        toml: toml.to_string(),
    };
    let send = session(proto::session_request::Request::SendManifests(proto::SendManifests {
        engine: 4,
        manifests: vec![manifest("claude", claude), manifest("codex", codex)],
    }));
    assert_eq!(control.ask(send).outcome(), proto::Outcome::Done);

    let deadline = Instant::now() + Duration::from_secs(2);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Some(proto::control_message::Message::Event(event)) = control.next_message(left) else {
            continue;
        };
        if let Some(proto::event::Event::PaneChanged(changed)) = event.event {
            let record = changed.pane.expect("a changed pane's record");
            assert_eq!(
                record.agent_state(),
                proto::AgentState::Working,
                "the working agent flapped when the app sent manifests"
            );
        }
    }
    assert_eq!(
        detected(&mut control, "p1"),
        (Some("claude".to_string()), proto::AgentState::Working)
    );
}

#[test]
fn what_an_agent_reported_about_itself_stays_while_it_runs_and_goes_with_it() {
    let home = Home::new("facts", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");

    // A statusline can report before detection has recognised the agent it belongs to.
    let model = proto::pane_request::Report {
        pane: "p1".to_string(),
        model: Some("Opus".to_string()),
        ..Default::default()
    };
    expect(&mut control, pane(proto::pane_request::Request::Report(model)), proto::Outcome::Done);
    type_line(&mut input, "p1", &home.agent("claude").display().to_string());
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);
    let facts = |control: &mut Control| {
        snapshot(control).panes.into_iter().find(|record| record.pane == "p1").and_then(|p| p.facts)
    };
    assert_eq!(facts(&mut control).and_then(|facts| facts.model).as_deref(), Some("Opus"));

    type_line(&mut input, "p1", "quit");
    until_detected(&mut control, "p1", None, proto::AgentState::Unknown);
    assert_eq!(facts(&mut control), None, "the agent's facts left with it");
}

/// A working agent stays working across a handoff: the new daemon goes on from where the old
/// one's detection was, rather than finding the agent anew and passing it through the grace a
/// newly recognized agent gets, as idle.
#[test]
fn a_working_agent_stays_working_across_a_handoff() {
    let home = Home::new("handoff", &[("claude.toml", probe_manifest())], &["claude"]);
    let mut daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);
    settle(&mut control, &mut input, "working", proto::AgentState::Working);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let mut control = daemon.connect();
    let subscribed = control.ask(subscribe_request());
    let Some(proto::answer::Detail::Snapshot(snapshot)) = subscribed.answer.detail else {
        panic!("no snapshot in {:?}", subscribed.answer)
    };
    let record = snapshot.panes.iter().find(|record| record.pane == "p1").unwrap();
    assert_eq!(record.agent_state(), proto::AgentState::Working, "handed over as working");
    // Past the three seconds a newly recognized agent is held idle for.
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut published = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Some(proto::control_message::Message::Event(event)) = control.next_message(left)
            && let Some(proto::event::Event::PaneChanged(changed)) = event.event
            && let Some(record) = changed.pane.filter(|record| record.pane == "p1")
        {
            published.push(record.agent_state());
        }
    }
    assert!(
        published.iter().all(|state| *state == proto::AgentState::Working),
        "published after the handoff: {published:?}"
    );
    assert_eq!(
        detected(&mut control, "p1"),
        (Some("claude".to_string()), proto::AgentState::Working)
    );
}

fn finished_unseen(control: &mut Control, pane: &str) -> bool {
    snapshot(control).panes.into_iter().find(|record| record.pane == pane).unwrap().finished_unseen
}

fn seen(control: &mut Control, panes: &[&str], outcome: proto::Outcome) {
    let seen =
        proto::pane_request::Seen { panes: panes.iter().map(|pane| (*pane).to_string()).collect() };
    expect(control, pane(proto::pane_request::Request::Seen(seen)), outcome);
}

fn unseen(control: &mut Control, pane_name: &str, outcome: proto::Outcome) {
    let unseen = proto::pane_request::Unseen { pane: pane_name.to_string() };
    expect(control, pane(proto::pane_request::Request::Unseen(unseen)), outcome);
}

/// Marking a pane unread gives its idle agent the finish nobody has seen, which a look clears
/// as it clears any other; there is none to give an agent at work or a pane with no agent.
#[test]
fn a_pane_marked_unread_reads_as_finished_until_somebody_sees_it() {
    let home = Home::new("marked-unread", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    unseen(&mut control, "p2", proto::Outcome::Refused);
    unseen(&mut control, "p9", proto::Outcome::NotThere);

    unseen(&mut control, "p1", proto::Outcome::Done);
    assert!(finished_unseen(&mut control, "p1"));
    unseen(&mut control, "p1", proto::Outcome::AlreadySo);
    seen(&mut control, &["p1"], proto::Outcome::Done);
    assert!(!finished_unseen(&mut control, "p1"));

    settle(&mut control, &mut input, "working", proto::AgentState::Working);
    unseen(&mut control, "p1", proto::Outcome::Refused);
    assert!(!finished_unseen(&mut control, "p1"), "an agent at work has finished nothing");
}

/// An agent that stops working with nobody looking has finished something unseen. The daemon
/// keeps that until somebody sees the pane, so it outlives the window that was not looking, and
/// every client connecting later hears it.
#[test]
fn a_finish_nobody_has_seen_is_kept_until_somebody_sees_it() {
    let home = Home::new("unseen", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);
    assert!(!finished_unseen(&mut control, "p1"), "an agent appearing has finished nothing");

    settle(&mut control, &mut input, "working", proto::AgentState::Working);
    settle(&mut control, &mut input, "idle", proto::AgentState::Idle);
    assert!(finished_unseen(&mut control, "p1"));
    drop(control);
    let mut control = daemon.connect();
    assert!(finished_unseen(&mut control, "p1"), "a client connecting later hears it");

    seen(&mut control, &["p1"], proto::Outcome::Done);
    assert!(!finished_unseen(&mut control, "p1"));
    seen(&mut control, &["p1"], proto::Outcome::AlreadySo);
    seen(&mut control, &["p1", "p9"], proto::Outcome::AlreadySo);
    seen(&mut control, &["p9"], proto::Outcome::NotThere);

    settle(&mut control, &mut input, "blocked", proto::AgentState::Blocked);
    settle(&mut control, &mut input, "idle", proto::AgentState::Idle);
    assert!(finished_unseen(&mut control, "p1"), "a prompt answered, then idle");
    settle(&mut control, &mut input, "working", proto::AgentState::Working);
    assert!(!finished_unseen(&mut control, "p1"), "working again is not done");

    type_line(&mut input, "p1", "quit");
    until_detected(&mut control, "p1", None, proto::AgentState::Unknown);
    assert!(finished_unseen(&mut control, "p1"), "it ended while working");

    // A window showing a pane that closed as it asked still has the others seen.
    seen(&mut control, &["p1", "p9"], proto::Outcome::Done);
    assert!(!finished_unseen(&mut control, "p1"), "seen alongside a pane that is gone");
}

fn report_waiting(control: &mut Control, waiting: &str) {
    let report = proto::pane_request::Report {
        pane: "p1".to_string(),
        waiting: Some(waiting.to_string()),
        ..Default::default()
    };
    expect(control, pane(proto::pane_request::Request::Report(report)), proto::Outcome::Done);
}

fn waiting_on(control: &mut Control) -> Option<String> {
    let record = snapshot(control).panes.into_iter().find(|record| record.pane == "p1").unwrap();
    record.facts.and_then(|facts| facts.waiting)
}

/// An agent that ends its turn to wait on work it started has not finished: nothing is marked
/// unseen while it waits, and a later turn that does not say it again forgets the wait as it
/// ends. Read off the screen here, so it holds for a harness with no hooks.
#[test]
fn an_agent_waiting_on_its_own_work_has_not_finished() {
    let home = Home::new("waiting", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);

    settle(&mut control, &mut input, "working", proto::AgentState::Working);
    report_waiting(&mut control, "the full gate");
    settle(&mut control, &mut input, "idle", proto::AgentState::Idle);
    assert!(!finished_unseen(&mut control, "p1"), "waiting is not done");
    assert_eq!(waiting_on(&mut control).as_deref(), Some("the full gate"));

    settle(&mut control, &mut input, "working", proto::AgentState::Working);
    settle(&mut control, &mut input, "idle", proto::AgentState::Idle);
    assert_eq!(waiting_on(&mut control), None, "the next turn forgets the wait as it ends");
    assert!(finished_unseen(&mut control, "p1"), "and ends as any other");

    report_waiting(&mut control, "a review");
    assert!(!finished_unseen(&mut control, "p1"), "said after the finish, it takes it back");
}

/// What an idle agent's screen says it waits on is its wait, as if it had said so - Claude Code's
/// done line counting background shells still running is one - so its turn ending there is no
/// finish; and the wait ends once the screen stops saying it.
#[test]
fn an_agent_whose_screen_says_it_waits_on_its_own_work_has_not_finished() {
    let home = Home::new("screen-waiting", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);

    settle(&mut control, &mut input, "working", proto::AgentState::Working);
    type_line(&mut input, "p1", "say probe-running");
    assert_eq!(waiting_on(&mut control), None, "at work, nothing is waited on");
    type_line(&mut input, "p1", "rest");
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);
    assert_eq!(waiting_on(&mut control).as_deref(), Some("its background shells"));
    assert!(!finished_unseen(&mut control, "p1"), "waiting is not done");

    settle(&mut control, &mut input, "working", proto::AgentState::Working);
    settle(&mut control, &mut input, "idle", proto::AgentState::Idle);
    assert_eq!(waiting_on(&mut control), None, "the screen no longer says it");
    assert!(finished_unseen(&mut control, "p1"), "and the turn ends as any other");
}

/// A wait the screen goes on showing runs out, as a dev server left running in the background
/// would hold it for good: the agent then reads idle, and the turn the wait held back is
/// finished after all.
#[test]
fn a_wait_its_screen_shows_too_long_runs_out_and_the_turn_finishes() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");

    settle(&mut control, &mut input, "working", proto::AgentState::Working);
    type_line(&mut input, "p1", "say probe-running");
    type_line(&mut input, "p1", "rest");
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);
    assert_eq!(waiting_on(&mut control).as_deref(), Some("its background shells"));
    assert!(!finished_unseen(&mut control, "p1"), "waiting is not done");

    let last_second = Duration::from_secs(1);
    daemon.advance(zeno_detect::Detector::SCREEN_WAIT.saturating_sub(last_second));
    assert_eq!(waiting_on(&mut control).as_deref(), Some("its background shells"));
    assert!(!finished_unseen(&mut control, "p1"));

    daemon.advance(last_second);
    assert_eq!(waiting_on(&mut control), None);
    assert!(finished_unseen(&mut control, "p1"), "the turn it held back is finished");
}

/// With hooks, the agent's own turn end settles a wait, not a working report. A sub-agent's
/// tool call can report working after the turn that declared the wait has ended, and is no new
/// turn of the agent's.
#[test]
fn a_wait_outlasts_a_working_report_after_the_turn_that_declared_it() {
    use proto::AgentState::{Idle, Working};
    let home = Home::new("waiting-hooks", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), Idle);

    assert_eq!(report_state(&mut control, "claude", Working).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Working);
    report_waiting(&mut control, "the full gate");
    assert_eq!(report_state(&mut control, "claude", Idle).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Idle);
    assert_eq!(waiting_on(&mut control).as_deref(), Some("the full gate"));

    assert_eq!(report_state(&mut control, "claude", Working).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Working);
    assert_eq!(
        waiting_on(&mut control).as_deref(),
        Some("the full gate"),
        "a working report with no turn end is no new turn"
    );
}

/// With hooks, a turn the agent ends without declaring the wait again ends it, and a person's
/// prompt ends it at once.
#[test]
fn a_wait_ends_with_the_next_turn_that_does_not_declare_it() {
    use proto::AgentState::{Idle, Working};
    let home = Home::new("waiting-turns", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), Idle);
    let turn = |control: &mut Control, waiting: Option<&str>| {
        assert_eq!(report_state(control, "claude", Working).outcome(), proto::Outcome::Done);
        until_detected(control, "p1", Some("claude"), Working);
        if let Some(waiting) = waiting {
            report_waiting(control, waiting);
        }
        assert_eq!(report_state(control, "claude", Idle).outcome(), proto::Outcome::Done);
        until_detected(control, "p1", Some("claude"), Idle);
    };

    turn(&mut control, Some("the full gate"));
    turn(&mut control, Some("the full gate"));
    assert_eq!(waiting_on(&mut control).as_deref(), Some("the full gate"), "declared again");
    assert!(!finished_unseen(&mut control, "p1"));
    turn(&mut control, None);
    assert_eq!(waiting_on(&mut control), None, "a turn that did not declare it");
    assert!(finished_unseen(&mut control, "p1"), "and the turn ends as any other");

    turn(&mut control, Some("a review"));
    let mut prompted = proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        waiting: Some(String::new()),
        ..Default::default()
    };
    prompted.set_state(Working);
    expect(
        &mut control,
        pane(proto::pane_request::Request::Report(prompted)),
        proto::Outcome::Done,
    );
    assert_eq!(waiting_on(&mut control), None, "a person's prompt");
}

/// A turn that ends a wait finishes as any turn does, even one the screen never read as working:
/// a woken turn with no tool call can end while the agent's last idle report still counts.
#[test]
fn a_wait_ended_by_a_turn_the_screen_never_saw_is_a_finish() {
    use proto::AgentState::{Idle, Working};
    let home = Home::new("waiting-quiet-turn", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), Idle);
    assert_eq!(report_state(&mut control, "claude", Working).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Working);
    report_waiting(&mut control, "the full gate");
    assert_eq!(report_state(&mut control, "claude", Idle).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Idle);
    assert!(!finished_unseen(&mut control, "p1"), "waiting is not finished");

    assert_eq!(report_state(&mut control, "claude", Idle).outcome(), proto::Outcome::Done);
    assert_eq!(waiting_on(&mut control), None, "a turn that did not declare it");
    assert!(
        finished_unseen(&mut control, "p1"),
        "the turn the awaited work woke finished, and nobody is told: the pane reads idle"
    );
}

/// A wait whose turn has already ended goes with the agent's next turn after a handoff, as it
/// does without one: an orchestrator waiting for the pane to be idle is waiting for that turn.
#[test]
fn a_wait_ends_with_the_next_turn_after_a_handoff() {
    use proto::AgentState::{Idle, Working};
    let home = Home::new("waiting-handoff", &[("claude.toml", probe_manifest())], &["claude"]);
    let mut daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), Idle);
    assert_eq!(report_state(&mut control, "claude", Working).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Working);
    report_waiting(&mut control, "the full gate");
    assert_eq!(report_state(&mut control, "claude", Idle).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Idle);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let mut control = daemon.connect();
    assert_eq!(waiting_on(&mut control).as_deref(), Some("the full gate"), "handed over");
    assert_eq!(report_state(&mut control, "claude", Working).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Working);
    assert_eq!(report_state(&mut control, "claude", Idle).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Idle);
    assert_eq!(
        waiting_on(&mut control),
        None,
        "the woken turn did not declare the wait, and the new daemon kept it anyway"
    );
}

/// What nobody has seen yet is still unseen after a handoff, since the pane's record goes over
/// whole.
#[test]
fn a_finish_nobody_has_seen_is_still_unseen_after_a_handoff() {
    let home = Home::new("unseen-handoff", &[("claude.toml", probe_manifest())], &["claude"]);
    let mut daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);
    settle(&mut control, &mut input, "working", proto::AgentState::Working);
    settle(&mut control, &mut input, "idle", proto::AgentState::Idle);
    assert!(finished_unseen(&mut control, "p1"));

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    assert!(finished_unseen(&mut daemon.connect(), "p1"));
}

fn report_state(control: &mut Control, agent: &str, state: proto::AgentState) -> proto::Answer {
    let mut report = proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: agent.to_string(),
        ..Default::default()
    };
    report.set_state(state);
    control.ask(pane(proto::pane_request::Request::Report(report))).answer
}

fn state_reported(control: &mut Control) -> bool {
    snapshot(control).panes.into_iter().find(|record| record.pane == "p1").unwrap().state_reported
}

#[test]
fn codex_does_not_finish_a_turn_after_a_brief_idle_spinner() {
    use proto::AgentState::{Idle, Unknown, Working};

    for hooked in [false, true] {
        let daemon = Daemon::start_held();
        let home = daemon.root().join("home");
        let codex = home.join("codex");
        zeno_harness::write_script(
            &codex,
            r#"printf '\033]0;example\007›\n\n  example idle\n'
while [ ! -f "$HOME/spinner" ]; do sleep 0.02; done
printf '\033[H\033[2J\033]0;⠹ example\007›\n\n  footer changed\n'
while [ ! -f "$HOME/clear-spinner" ]; do sleep 0.02; done
printf '\033[H\033[2J\033]0;example\007›\n\n  example ready\n'
IFS= read -r prompt || exit 1
printf '\033[H\033[2J\033]0;⠹ example\007◦ Working (0s • esc to interrupt)\n›\n'
while [ ! -f "$HOME/finish-turn" ]; do sleep 0.02; done
printf '\033[H\033[2J\033]0;example\007• Finished.\n\n›\n'
while IFS= read -r line; do :; done
"#,
        );
        let mut control = daemon.connect();
        let mut input = Input::connect(daemon.socket_path());
        run_agent(&mut control, &mut input, "p1", &codex);
        until_detected(&mut control, "p1", Some("codex"), Unknown);
        daemon.advance(Duration::from_secs(3));
        until_detected(&mut control, "p1", Some("codex"), Idle);
        if hooked {
            assert_eq!(report_state(&mut control, "codex", Idle).outcome(), proto::Outcome::Done);
            daemon.settle();
            assert!(state_reported(&mut control));
        }

        daemon.advance(Duration::from_hours(16));
        std::fs::write(home.join("spinner"), "").unwrap();
        until_text(&mut control, "p1", "footer changed");
        daemon.settle();
        daemon.advance(Duration::from_millis(1505));
        let during = record(&mut control, "p1");
        std::fs::write(home.join("clear-spinner"), "").unwrap();
        until_text(&mut control, "p1", "example ready");
        daemon.advance(Duration::from_secs(1));
        until_detected(&mut control, "p1", Some("codex"), Idle);
        let after = record(&mut control, "p1");
        assert!(!after.finished_unseen && after.turn.is_none(), "hooked={hooked} {after:?}");
        assert_eq!(during.agent_state(), Idle, "hooked={hooked} {during:?}");

        type_line(&mut input, "p1", "the actual request");
        until_text(&mut control, "p1", "Working (0s");
        daemon.settle();
        assert_eq!(record(&mut control, "p1").agent_state(), Working);
        if hooked {
            assert_eq!(report_state(&mut control, "codex", Idle).outcome(), proto::Outcome::Done);
        }
        std::fs::write(home.join("finish-turn"), "").unwrap();
        until_text(&mut control, "p1", "Finished.");
        daemon.advance(Duration::from_secs(1));
        until_detected(&mut control, "p1", Some("codex"), Idle);
        assert!(record(&mut control, "p1").finished_unseen);
    }
}

#[test]
fn codex_stays_working_while_its_homebrew_update_runs_in_its_foreground_group() {
    agent_waiting_for_a_child(
        "brew",
        "upgrade --cask private-fixture-cask",
        proto::AgentState::Working,
    );
}

#[test]
fn a_live_agent_can_read_idle_with_an_unrelated_child_in_its_foreground_group() {
    agent_waiting_for_a_child("language-server", "", proto::AgentState::Idle);
}

fn agent_waiting_for_a_child(child: &str, arguments: &str, while_running: proto::AgentState) {
    use proto::AgentState::{Idle, Unknown, Working};

    let daemon = Daemon::start_held_laid_out("codex", zeno_harness::Layout::Override);
    let child_path = daemon.agent_path().with_file_name(child);
    zeno_harness::write_script(
        &child_path,
        "printf '%s\n' \"$$\" > \"$HOME/child-pid\"\n\
         printf 'probe-state:idle\n'\n\
         while [ ! -f \"$HOME/release-child\" ]; do sleep 0.05; done\n",
    );
    zeno_harness::write_script(
        &daemon.agent_path(),
        &format!(
            "printf '%s\n' \"$$\" > \"$HOME/agent-pid\"\n\
             printf '\\033[?1049hprobe-state:working\n'\n\
             read -r go\n\
             printf '\\033[?1049l'\n\
             '{}' {arguments}\n\
             printf 'child finished\n'\n",
            child_path.display()
        ),
    );
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &daemon.agent_path());
    until_detected(&mut control, "p1", Some("codex"), Unknown);
    daemon.advance(Duration::from_secs(3));
    until_detected(&mut control, "p1", Some("codex"), Working);

    type_line(&mut input, "p1", "launch child");
    let home = daemon.root().join("home");
    let agent_pid = written(&home.join("agent-pid")).trim().parse::<libc::pid_t>().unwrap();
    let child_pid = written(&home.join("child-pid")).trim().parse::<libc::pid_t>().unwrap();
    // SAFETY: getpgid only queries the two fixture processes held open until release-child.
    let (agent_group, child_group) =
        unsafe { (libc::getpgid(agent_pid), libc::getpgid(child_pid)) };
    assert_eq!(agent_group, agent_pid, "the agent leads the foreground job");
    assert_eq!(child_group, agent_group, "the updater runs in the agent's own job");
    until_text(&mut control, "p1", "probe-state:idle");
    assert_eq!(report_state(&mut control, "codex", Idle).outcome(), proto::Outcome::Done);
    daemon.advance(Duration::from_secs(1));

    let running = record(&mut control, "p1");
    assert_eq!(running.harness.as_deref(), Some("codex"));
    assert_eq!(running.agent_state(), while_running, "{running:?}");
    if while_running == Working {
        assert!(!running.finished_unseen, "the turn has not finished");
    }
    assert!(!format!("{running:?}").contains("private-fixture-cask"));
    assert!(!written(&daemon.root().join("daemon.log")).contains("private-fixture-cask"));

    std::fs::write(home.join("release-child"), "").unwrap();
    until_text(&mut control, "p1", "child finished");
    until_detected(&mut control, "p1", None, Unknown);
}

#[test]
fn program_status_needs_manifest_opt_in_and_gives_way_to_screen_and_hook() {
    use proto::AgentState::{Unknown, Working};
    use proto::StateSource::{Hook, Process, Screen};
    use proto::program_status::State::Idle;

    let manifest = probe_manifest()
        .replace("min_engine_version = 20", "min_engine_version = 22")
        .replace("probe-state:idle", "no idle marker")
        .replace("^PROBE-PROMPT>", "^no idle prompt>");
    let home = Home::new("trust-program-status", &[("claude.toml", &manifest)], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), Unknown);
    type_line(&mut input, "p1", "program-status state=idle");
    let held = until_some("the root OSC record", || {
        let held = record(&mut control, "p1");
        held.program_status.iter().any(|status| status.id.is_empty()).then_some(held)
    });
    assert!(!held.program_status.iter().any(proto::ProgramStatus::is_command), "an agent's pane");
    assert_eq!((held.agent_state(), held.state_source()), (Unknown, Process));
    assert!(held.display_program_status().is_none());
    assert!(!held.state_reported);

    for trust in [true, false, true] {
        let override_toml = format!("trust_osc_7501 = {trust}\n{manifest}");
        std::fs::write(home.overrides().join("claude.toml"), override_toml).unwrap();
        let send = session(proto::session_request::Request::SendManifests(proto::SendManifests {
            engine: 0,
            manifests: Vec::new(),
        }));
        // The background overrides watcher may already have reloaded the directory before
        // SendManifests arrives, in which case AlreadySo is valid and the check below confirms
        // the new trust_osc_7501 value took effect.
        let answer = control.ask(send);
        assert!(
            matches!(answer.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo),
            "expected Done or AlreadySo, got {:?}",
            answer.outcome()
        );
        let held = record(&mut control, "p1");
        assert_eq!((held.agent_state(), held.state_source()), (Unknown, Process));
        assert_eq!(
            held.display_program_status().map(proto::ProgramStatus::state),
            trust.then_some(Idle)
        );
    }

    type_line(&mut input, "p1", "working");
    until_detected(&mut control, "p1", Some("claude"), Working);
    let held = record(&mut control, "p1");
    assert_eq!(held.state_source(), Screen);
    assert!(held.display_program_status().is_none());
    assert_eq!(report_state(&mut control, "claude", Working).outcome(), proto::Outcome::Done);
    let held = until_some("the same state to come from the hook", || {
        let held = record(&mut control, "p1");
        (held.state_source() == Hook).then_some(held)
    });
    assert_eq!(held.agent_state(), Working);
    assert!(held.display_program_status().is_none());
    assert_eq!(held.program_status[0].state(), Idle);
}

/// A report goes with the pane: after a handoff the new daemon holds the agent at what it said,
/// not at what the rules read, until something ends the report.
#[test]
fn an_agents_own_report_survives_a_handoff() {
    use proto::AgentState::{Blocked, Idle};
    let home = Home::new("reported-handoff", &[("claude.toml", probe_manifest())], &["claude"]);
    let mut daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), Idle);
    assert_eq!(report_state(&mut control, "claude", Blocked).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Blocked);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let mut control = daemon.connect();
    assert_eq!(detected(&mut control, "p1"), (Some("claude".to_string()), Blocked));
    assert!(state_reported(&mut control), "the successor says whose word it is");
}

/// An agent's own word on its state outranks what its screen reads while it is fresh. A
/// working report the screen stops moving under goes stale - an agent interrupted mid-turn
/// says nothing - and the rules take over again.
#[test]
fn an_agents_own_report_wins_until_its_screen_stops_moving() {
    let home = Home::new("reported", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);

    let answer = report_state(&mut control, "claude", proto::AgentState::Working);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Working);
    assert!(state_reported(&mut control));

    // Nothing is drawn from here on, so the report goes stale after ten quiet seconds.
    until(
        "the report to go stale",
        || detected(&mut control, "p1").1 == proto::AgentState::Idle,
        (),
    );
    assert!(!state_reported(&mut control));

    let refused = report_state(&mut control, "", proto::AgentState::Idle);
    assert_eq!(refused.outcome(), proto::Outcome::Refused, "a state needs its agent");
    let refused = report_state(&mut control, "claude", proto::AgentState::Unknown);
    assert_eq!(refused.outcome(), proto::Outcome::Refused, "unknown is not reported");
}

const CLAUDE_CODE_HOOKS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../extras/harnesses/claude/plugin/hooks/hooks.json"
));

/// The command in the first entry `extras/harnesses/claude/plugin/hooks/hooks.json` has for `event`, and its
/// matcher: the one that reports what the event means. A later entry reports something else,
/// such as the prompt `UserPromptSubmit` accepted.
pub(super) fn claude_code_hook(event: &str) -> (Option<String>, String) {
    let hooks: serde_json::Value = serde_json::from_str(CLAUDE_CODE_HOOKS).unwrap();
    let groups = hooks["hooks"][event].as_array().unwrap_or_else(|| panic!("no {event} hook"));
    let matcher = groups[0]["matcher"].as_str().map(str::to_string);
    let commands = groups[0]["hooks"].as_array().unwrap();
    assert_eq!(commands.len(), 1, "one {event} command");
    (matcher, commands[0]["command"].as_str().unwrap().to_string())
}

/// Claude Code's hooks, run as Claude Code runs a command hook - by `sh -c`, in the pane's
/// environment - report the state each event means. The events and matchers are Claude Code's
/// documented ones: a prompt submitted and a tool finished mean working, a permission prompt or
/// a question waiting on you means blocked, and a turn that ended, well or not, means idle.
#[test]
fn claude_codes_hooks_report_working_blocked_and_idle() {
    use proto::AgentState::{Blocked, Idle, Working};
    let home = Home::new("hooks", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), Idle);

    let hook_input = daemon.root().join("hook-input.json");
    std::fs::write(&hook_input, "{}").unwrap();
    let events = [
        ("UserPromptSubmit", None, Working),
        ("PermissionRequest", None, Blocked),
        ("PostToolUse", None, Working),
        ("PermissionRequest", None, Blocked),
        ("PostToolUseFailure", None, Working),
        ("Notification", Some("permission_prompt|elicitation_dialog"), Blocked),
        ("Stop", None, Idle),
        ("UserPromptSubmit", None, Working),
        ("StopFailure", None, Idle),
    ];
    for (event, matcher, state) in events {
        let (matched, command) = claude_code_hook(event);
        assert_eq!(matched.as_deref(), matcher, "{event}'s matcher");
        let mut hook = std::process::Command::new("/bin/sh");
        hook.args(["-c", &command])
            .env("ZENO_DAEMON", env!("CARGO_BIN_EXE_zeno-daemon"))
            .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
            .env("ZENO_PANE", "p1")
            .stdin(std::fs::File::open(&hook_input).unwrap());
        let ran = zeno_harness::until_exit(&format!("{event}'s hook"), &mut hook);
        assert!(ran.success(), "{event}'s hook");
        until_detected(&mut control, "p1", Some("claude"), state);
        assert!(state_reported(&mut control), "{event} is the agent's own word");
    }
}

fn adapter(control: &mut Control) -> proto::Adapter {
    record(control, "p1").adapter()
}

/// An agent says nothing of its adapter until it ends a turn, since Codex's reports only once it
/// is prompted; a turn ended without a report is an adapter missing, and one report ends that.
#[test]
fn an_agent_that_ends_a_turn_without_reporting_has_a_silent_adapter() {
    use proto::AgentState::{Idle, Working};
    let home = Home::new("adapter-silent", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), Idle);
    assert_eq!(adapter(&mut control), proto::Adapter::Unsaid, "no turn has ended yet");

    settle(&mut control, &mut input, "working", Working);
    assert_eq!(adapter(&mut control), proto::Adapter::Unsaid, "the turn is still going");
    settle(&mut control, &mut input, "idle", Idle);
    assert_eq!(adapter(&mut control), proto::Adapter::Silent);

    assert_eq!(report_state(&mut control, "claude", Working).outcome(), proto::Outcome::Done);
    assert_eq!(adapter(&mut control), proto::Adapter::Reporting);

    type_line(&mut input, "p1", "quit");
    until_detected(&mut control, "p1", None, proto::AgentState::Unknown);
    assert_eq!(adapter(&mut control), proto::Adapter::Unsaid, "it went with the agent");
}

/// What a statusline reports - the context, the model, the session's name - is not the adapter:
/// Claude Code runs a statusline with no plugin installed, and the pane must still read silent.
#[test]
fn a_statusline_report_alone_leaves_the_adapter_silent() {
    use proto::AgentState::{Idle, Working};
    let home = Home::new("adapter-statusline", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), Idle);

    let statusline = proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        context_used: Some(49.0),
        model: Some("Opus".to_string()),
        cost_usd: Some(1.5),
        session_name: Some(String::new()),
        ..Default::default()
    };
    expect(
        &mut control,
        pane(proto::pane_request::Request::Report(statusline)),
        proto::Outcome::Done,
    );
    assert_eq!(adapter(&mut control), proto::Adapter::Unsaid, "a statusline is not the adapter");

    settle(&mut control, &mut input, "working", Working);
    settle(&mut control, &mut input, "idle", Idle);
    assert_eq!(adapter(&mut control), proto::Adapter::Silent);
}

/// A report before detection names an agent is nobody's: it may be the last word of an agent
/// that has left. The agent's own reports count, and the new daemon in a handoff knows it.
#[test]
fn an_adapter_counts_once_its_agent_is_named_and_is_handed_over() {
    use proto::AgentState::{Idle, Working};
    let home = Home::new("adapter-handoff", &[("claude.toml", probe_manifest())], &["claude"]);
    let mut daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    let model = proto::pane_request::Report {
        pane: "p1".to_string(),
        model: Some("Opus".to_string()),
        ..Default::default()
    };
    expect(&mut control, pane(proto::pane_request::Request::Report(model)), proto::Outcome::Done);
    type_line(&mut input, "p1", &home.agent("claude").display().to_string());
    until_detected(&mut control, "p1", Some("claude"), Idle);
    assert_eq!(adapter(&mut control), proto::Adapter::Unsaid, "a report from no agent");

    assert_eq!(report_state(&mut control, "claude", Working).outcome(), proto::Outcome::Done);
    assert_eq!(report_state(&mut control, "claude", Idle).outcome(), proto::Outcome::Done);
    until_detected(&mut control, "p1", Some("claude"), Idle);
    assert_eq!(adapter(&mut control), proto::Adapter::Reporting);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    assert_eq!(adapter(&mut daemon.connect()), proto::Adapter::Reporting);
}

/// A report naming an agent the pane does not run is no word from the pane's adapter.
#[test]
fn a_report_from_another_agent_is_not_the_panes_adapter() {
    let home = Home::new("adapter-other", &[("claude.toml", probe_manifest())], &["claude"]);
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    run_agent(&mut control, &mut input, "p1", &home.agent("claude"));
    until_detected(&mut control, "p1", Some("claude"), proto::AgentState::Idle);
    report_state(&mut control, "codex", proto::AgentState::Working);
    assert_eq!(adapter(&mut control), proto::Adapter::Unsaid);
}

/// The fake agent at a dialog in p1 once it has taken `line` there, on a held clock, and a
/// subscription to what the daemon publishes after it. The agent has read the line and drawn its
/// dialog again: the terminal echoes what is typed, and a dialog with the echo in it, sitting
/// still, is read as the next one.
fn at_a_dialog_after(line: &str) -> (Daemon, Control) {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent_at_a_dialog("p1");
    daemon.type_into("p1", line);
    until_text(&mut control, "p1", "tick 1");
    daemon.settle();
    until(
        "the dialog drawn again to read blocked",
        || {
            daemon.advance(DIALOG_READ_AGAIN);
            record(&mut control, "p1").agent_state() == proto::AgentState::Blocked
        },
        (),
    );
    let mut watcher = daemon.connect();
    expect(&mut watcher, subscribe_request(), proto::Outcome::Done);
    (daemon, watcher)
}

/// The states published for p1, a run of the same state counted once, until `last` is.
fn published_until(watcher: &mut Control, last: proto::AgentState) -> Vec<proto::AgentState> {
    let deadline = Instant::now() + SETTLE_LIMIT;
    let mut published = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Some(proto::control_message::Message::Event(event)) = watcher.next_message(left)
            && let Some(proto::event::Event::PaneChanged(changed)) = event.event
            && let Some(record) = changed.pane.filter(|record| record.pane == "p1")
        {
            let state = record.agent_state();
            if published.last() != Some(&state) {
                published.push(state);
            }
            if state == last {
                return published;
            }
        }
    }
    panic!("p1 never read {last:?}; published {published:?}");
}

/// A dialog answered with a Return reads working until the screen shows what came of the key,
/// and never blocked after it: `pane wait --until idle,blocked` sent just after the key would
/// otherwise be answered by the dialog the key had closed.
#[test]
fn a_dialog_answered_reads_working_and_then_what_follows() {
    let (daemon, mut watcher) = at_a_dialog_after("deaf 600");
    daemon.type_into("p1", "idle");
    daemon.advance(SHORT_OF_A_LOST_KEY);
    daemon.advance(DIALOG_READ_AGAIN);
    assert_eq!(
        record(&mut daemon.connect(), "p1").agent_state(),
        proto::AgentState::Working,
        "with the dialog still drawn, and the key not yet read"
    );

    daemon.hear_again_unasked();
    until_text(&mut daemon.connect(), "p1", "PROBE-STATE:IDLE");
    daemon.advance(DIALOG_READ_AGAIN);
    let published = published_until(&mut watcher, proto::AgentState::Idle);
    assert_eq!(
        published,
        [proto::AgentState::Working, proto::AgentState::Idle],
        "published after the Return"
    );
}

/// A Return the agent never takes leaves its dialog as it was, and the pane reads blocked again
/// once the window for the screen to change has run out.
#[test]
fn a_return_lost_at_a_dialog_reads_blocked_again() {
    // Its own Return is taken; every later one is discarded.
    let (daemon, mut watcher) = at_a_dialog_after("heedless");
    daemon.type_into("p1", "");
    daemon.advance(SHORT_OF_A_LOST_KEY);
    daemon.advance(DIALOG_READ_AGAIN);
    let state = record(&mut daemon.connect(), "p1").agent_state();
    assert_eq!(state, proto::AgentState::Working, "too soon to give up");

    daemon.advance(Duration::from_secs(2));
    daemon.advance(DIALOG_READ_AGAIN);
    let published = published_until(&mut watcher, proto::AgentState::Blocked);
    assert_eq!(published, [proto::AgentState::Working, proto::AgentState::Blocked]);
}

/// An agent that prints nothing, reported on the moment its pane is made - a statusline's model,
/// as the phone client's smoke test sends, and an idle state, as a hook does - is found all the same, and
/// its record names it. A state report ticks detection at once, which can probe the pane while
/// its command is still exec'ing. Several panes, since the phone client saw about one run in five lose.
#[test]
fn a_silent_agent_reported_before_it_is_found_is_found() {
    let home = Home::new("silent", &[], &[]);
    let agent = home.agent("claude");
    zeno_harness::write_script(&agent, "while :; do sleep 1; done\n");
    let daemon = home.daemon();
    let mut control = daemon.connect();
    let panes: Vec<String> = (1..=8).map(|n| format!("p{n}")).collect();
    for name in &panes {
        let create = proto::pane_request::Create {
            command: Some(agent.display().to_string()),
            ..create(name, in_new_tab(&format!("t-{name}")))
        };
        make(&mut control, create);
        let mut report = proto::pane_request::Report {
            pane: name.clone(),
            harness: "claude".to_string(),
            ..Default::default()
        };
        report.set_state(proto::AgentState::Idle);
        control.ask(pane(proto::pane_request::Request::Report(report)));
        let model = proto::pane_request::Report {
            pane: name.clone(),
            model: Some("a-model".to_string()),
            ..Default::default()
        };
        control.ask(pane(proto::pane_request::Request::Report(model)));
    }
    for name in &panes {
        let control = std::cell::RefCell::new(&mut control);
        until(
            &format!("{name} to run claude"),
            || record(&mut control.borrow_mut(), name).harness.as_deref() == Some("claude"),
            || format!("{name} is {:?}", record(&mut control.borrow_mut(), name).harness),
        );
    }
}

/// A pane that comes back from a restart as a shell needs the log to say when its agent went and
/// when its resume went with it.
#[test]
fn the_log_says_an_agent_came_and_went_and_that_its_resume_went_with_it() {
    let (daemon, mut control) =
        crate::restart::reported_on(Daemon::start_held(), "--model opus", "s-logged");

    daemon.type_into("p1", "quit");
    crate::resume::until_agent_left(&mut control);
    daemon.advance(crate::resume::RESUME_KEPT);

    let log = until_some("the log to say p1's resume was dropped", || {
        std::fs::read_to_string(daemon.root().join("daemon.log"))
            .ok()
            .filter(|log| log.contains("session.resume.dropped"))
    });
    let line = |event: &str, with: &str| {
        log.lines().any(|line| line.contains(event) && line.contains(with))
    };
    assert!(
        line("daemon.agent.changed", "\"from\":\"\",\"pane\":\"p1\",\"to\":\"claude\""),
        "{log}"
    );
    assert!(
        line("daemon.agent.changed", "\"from\":\"claude\",\"pane\":\"p1\",\"to\":\"\""),
        "{log}"
    );
    assert!(line("session.resume.dropped", "\"session\":\"s-logged\""), "{log}");
    assert!(line("session.resume.dropped", "its agent left the pane"), "{log}");
}
