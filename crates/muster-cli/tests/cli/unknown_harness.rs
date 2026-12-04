//! A harness Muster has never heard of, held to every capability a bundled one has.
//!
//! The fake agent runs as `sprocket`, an id no built-in manifest has, known to the daemon only
//! by the manifest in its home's `~/.muster/agent-detection/`, the way a person's own harness
//! would be. Each check drives it through the commands that person would run - `muster window`,
//! `muster pane`, `muster msg`, `muster harness` - against a real daemon, with no window
//! answering. A check that fails today runs anyway, inside [`waits_on`], naming the card whose
//! work it waits for.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use muster_daemon_proto as proto;
use muster_harness::requests::{create, in_new_tab, make, snapshot};
use muster_harness::{Control, Daemon, until, until_some};
use serde_json::Value;

/// The fake harness's id. [`no_built_in_manifest_has_the_id`] keeps it unknown to Muster.
const ID: &str = "sprocket";

/// The daemon's quiet period: how long nothing may have been typed into a pane before a post
/// rings it.
const QUIET: std::time::Duration = std::time::Duration::from_secs(3);

/// The fake harness running in `p1`, idle and identified, on a daemon of its own.
struct Sprocket {
    daemon: Daemon,
    control: Control,
    /// `$MUSTER_HOME` for the CLI, with no window's socket in it.
    home: PathBuf,
}

impl Sprocket {
    fn running() -> Sprocket {
        Sprocket::running_with(&[])
    }

    /// [`Sprocket::running`], with more in the daemon's environment.
    fn running_with(environment: &[(&str, &str)]) -> Sprocket {
        let sprocket = Sprocket::started(environment);
        sprocket.daemon.run_agent("p1");
        sprocket
    }

    /// The daemon and an empty `p1`, the fake not yet started in it.
    fn started(environment: &[(&str, &str)]) -> Sprocket {
        let daemon = Daemon::start_detecting_as(ID, environment);
        let mut control = daemon.connect();
        make(&mut control, create("p1", in_new_tab("t1")));
        let home = daemon.root().join("cli-home");
        std::fs::create_dir_all(home.join("state")).unwrap();
        Sprocket { daemon, control, home }
    }

    /// The real `muster`, outside every pane, with no window to answer: the daemon does.
    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_muster"));
        command
            .args(arguments)
            .env_clear()
            .env("HOME", &self.home)
            .env("MUSTER_HOME", &self.home)
            .env("MUSTER_SOCKET", self.daemon.root().join("no-window.sock"))
            .env("MUSTER_DAEMON_SOCKET", self.daemon.socket_path())
            .stdin(Stdio::null());
        command
    }

    fn muster(&self, arguments: &[&str]) -> Output {
        self.command(arguments).output().expect("the muster binary runs")
    }

    /// `muster` run as the agent in `pane` runs it, from its hooks.
    fn muster_in(&self, pane: &str, arguments: &[&str]) -> Output {
        self.command(arguments).env("MUSTER_PANE", pane).output().expect("the muster binary runs")
    }

    fn window(&self) -> Value {
        let ran = self.muster(&["window", "--json"]);
        serde_json::from_str(&ok(&ran)).expect("`muster window --json` is JSON")
    }

    /// What `muster window --json` says of p1.
    fn p1(&self) -> Value {
        let window = self.window();
        all_panes(&window)
            .into_iter()
            .find(|pane| pane["pane"] == "p1" || pane["id"] == "p1")
            .unwrap_or_else(|| panic!("no p1 in {window}"))
    }

    fn record(&mut self) -> proto::Pane {
        snapshot(&mut self.control)
            .panes
            .into_iter()
            .find(|pane| pane.pane == "p1")
            .expect("the daemon holds p1")
    }

    /// The fake runs `$MUSTER_DAEMON report` with `arguments`, as a harness's hook does, and
    /// waits until the report has been answered.
    fn hook(&self, arguments: &str) {
        let before = self.reported().len();
        self.daemon.type_into("p1", &format!("hook --agent {ID} {arguments}"));
        let status =
            until_some("the fake's hook to report", || self.reported().get(before).cloned());
        assert_eq!(status, "hook 0", "`report --agent {ID} {arguments}` failed");
    }

    fn reported(&self) -> Vec<String> {
        lines(&self.daemon.root().join("home/fake-agent-reported"))
    }

    /// Every line the fake has read, from whoever typed it.
    fn heard(&self) -> Vec<String> {
        lines(&self.daemon.root().join("home/fake-agent-heard"))
    }

    fn until_heard(&self, what: &str, matches: impl Fn(&str) -> bool) -> String {
        until_some(what, || self.heard().into_iter().find(|line| matches(line)))
    }
}

fn lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap_or_default().lines().map(str::to_string).collect()
}

/// Every pane `muster window --json` lists, in whichever tabs.
fn all_panes(window: &Value) -> Vec<Value> {
    let mut found = Vec::new();
    collect_panes(window, &mut found);
    found
}

fn collect_panes(value: &Value, found: &mut Vec<Value>) {
    match value {
        Value::Object(object) => {
            if let Some(Value::Array(panes)) = object.get("panes") {
                found.extend(panes.iter().cloned());
            }
            for (key, nested) in object {
                if key != "panes" {
                    collect_panes(nested, found);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect_panes(item, found)),
        _ => {}
    }
}

#[track_caller]
fn ok(output: &Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim_end()
    );
    String::from_utf8_lossy(&output.stdout).trim_end().to_string()
}

/// Runs `check`, which fails today until `card` lands, and fails itself once the check passes,
/// so the evidence keeps running and the card's work is noticed when it arrives. The check is the
/// real one, never weakened; what it printed on failing is above this test's own message.
fn waits_on(card: &str, why: &str, check: impl FnOnce()) {
    let passed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)).is_ok();
    assert!(
        !passed,
        "this check passes now, so what it waited on has landed ({card}: {why}). Call the check \
         directly instead of through waits_on, and move {card} on."
    );
}

/// Without this, the suite would quietly become one more test of a bundled harness.
#[test]
fn no_built_in_manifest_has_the_id() {
    let built_in = muster_detect::Manifests::built_in();
    assert_eq!(built_in.agent_named(ID), None, "a built-in manifest answers to {ID}");
}

/// The precondition of every other check: with its manifest gone from the daemon's home, the
/// fake is no agent at all, and the daemon lists no such harness.
#[test]
fn without_its_user_files_the_fake_is_no_agent() {
    let mut sprocket = Sprocket::started(&[("MUSTER_DAEMON_OVERRIDES_LOOK_MS", "100")]);
    let manifest = sprocket.daemon.root().join(format!("home/.muster/agent-detection/{ID}.toml"));
    std::fs::remove_file(&manifest).expect("the harness wrote the manifest");
    until_some("the daemon to forget the manifest", || {
        let listed = sprocket.muster(&["--json", "harness", "list"]);
        let listed: Value = serde_json::from_slice(&listed.stdout).ok()?;
        let ids: Vec<&Value> = listed["manifests"].as_array()?.iter().map(|m| &m["id"]).collect();
        (!ids.is_empty() && !ids.iter().any(|id| *id == ID)).then_some(())
    });

    let agent = sprocket.daemon.agent_path();
    sprocket.daemon.type_into("p1", &agent.display().to_string());
    muster_harness::requests::until_text(&mut sprocket.control, "p1", "PROBE-STATE:IDLE");
    // Detection names an agent within its first tick of seeing its process; give it several.
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(sprocket.record().agent, None, "a process nobody's manifest names is no agent");
}

#[test]
fn it_is_identified_from_the_files_in_its_home() {
    let mut sprocket = Sprocket::running();
    assert_eq!(sprocket.record().agent.as_deref(), Some(ID));

    let listed: Value =
        serde_json::from_str(&ok(&sprocket.muster(&["--json", "harness", "list"]))).unwrap();
    let manifest = listed["manifests"]
        .as_array()
        .and_then(|all| all.iter().find(|manifest| manifest["id"] == ID))
        .unwrap_or_else(|| panic!("{ID} is not listed: {listed}"));
    assert_eq!(manifest["source"], "override");
    let path = sprocket.daemon.root().join(format!("home/.muster/agent-detection/{ID}.toml"));
    assert_eq!(manifest["path"], path.display().to_string().as_str());
}

#[test]
fn its_state_is_read_off_its_screen() {
    use proto::AgentState::{Blocked, Idle, Working};
    let sprocket = Sprocket::running();
    for (state, word) in [(Working, "working"), (Blocked, "blocked"), (Idle, "idle")] {
        let wait = sprocket
            .command(&["pane", "wait", "--pane", "p1", "--until", word, "--timeout", "60"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        sprocket.daemon.set_agent_state("p1", state);
        let waited = ok(&wait.wait_with_output().unwrap());
        assert!(waited.starts_with("p1  "), "{waited}");
    }
}

#[test]
fn its_own_report_of_its_state_is_taken() {
    let mut sprocket = Sprocket::running();
    sprocket.hook("--state working");
    until(
        "p1 to read working from the report while its screen says idle",
        || sprocket.record().agent_state() == proto::AgentState::Working,
        (),
    );
    let record = sprocket.record();
    assert!(record.state_reported, "the state is the agent's own word: {record:?}");
    assert_eq!(record.adapter(), proto::Adapter::Reporting);
}

#[test]
fn a_post_rings_its_prompt() {
    let sprocket = Sprocket::running();
    std::thread::sleep(QUIET + std::time::Duration::from_millis(500));
    let posted = ok(&sprocket.muster(&["msg", "--as", "lead", "post", "--to", "p1", "a brief"]));
    assert!(posted.contains("woke: "), "an idle agent at an empty prompt is rung: {posted}");
    let rung = sprocket
        .until_heard("the ring to be typed into its prompt", |line| line.starts_with("[muster]"));
    assert!(rung.contains("1 to you, from lead"), "{rung}");
}

/// With its session's id reported, a post runs the wake command its manifest names, and types
/// nothing into the pane.
#[test]
fn a_post_runs_its_wake_command_once_its_session_is_known() {
    let sprocket = Sprocket::running();
    sprocket.hook("--session-id s-1");
    ok(&sprocket.muster(&["msg", "--as", "lead", "post", "--to", "p1", "a brief"]));
    let woken = until_some("the wake command to run", || {
        lines(&sprocket.daemon.root().join("home/fake-agent-woken")).into_iter().next()
    });
    assert!(woken.starts_with("s-1|[muster]"), "{woken}");
    std::thread::sleep(QUIET + std::time::Duration::from_secs(1));
    let rung: Vec<String> =
        sprocket.heard().into_iter().filter(|line| line.starts_with("[muster]")).collect();
    assert_eq!(rung, Vec::<String>::new(), "the wake was typed into the pane as well");
}

/// The fake runs `muster msg read --from-hook` as a harness runs a hook: a child of the agent, in
/// its process group, in its pane's environment. Nothing on this path reads a manifest, so it
/// holds for any id; what this shows is that it holds for one Muster does not know.
#[test]
fn its_hooks_fetch_what_it_was_sent() {
    let sprocket = Sprocket::running();
    ok(&sprocket.muster_in("p1", &["msg", "join", "--group", "crew"]));
    ok(&sprocket.muster(&["msg", "--as", "lead", "join", "--group", "crew"]));
    sprocket.muster(&["msg", "--as", "lead", "post", "--group", "crew", "read me from a hook"]);

    let before = sprocket.reported().len();
    // Linked under the daemon's root, whose path has no space, since the fake splits the line it
    // is typed into words and the built binary's own path may have one.
    let muster = sprocket.daemon.root().join("muster");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_muster"), &muster).unwrap();
    let read = format!("hook-run {} msg read --if-unread --from-hook", muster.display());
    sprocket.daemon.type_into("p1", &read);
    let status = until_some("the fake's hook to run", || sprocket.reported().get(before).cloned());
    let home = sprocket.daemon.root().join("home");
    let said = std::fs::read_to_string(home.join("fake-agent-hook-said")).unwrap_or_default();
    assert_eq!(status, "hook-run 0", "{said}");
    let fetched = std::fs::read_to_string(home.join("fake-agent-hook-out")).unwrap_or_default();
    assert!(fetched.contains("read me from a hook"), "{fetched}{said}");
    let again = ok(&sprocket.muster_in("p1", &["msg", "read", "--if-unread"]));
    assert_eq!(again, "", "the hook's read marked it read");
}

#[test]
fn renaming_its_pane_names_its_session() {
    let sprocket = Sprocket::running();
    ok(&sprocket.muster(&["pane", "rename", "--pane", "p1", "builder"]));
    sprocket.until_heard("its rename line to be typed", |line| line == "/rename builder");
}

#[test]
fn it_is_compacted_by_its_own_command() {
    let sprocket = Sprocket::running();
    ok(&sprocket.muster(&["pane", "compact", "--pane", "p1", "keep", "the", "plan"]));
    sprocket.until_heard("its compact line to be typed", |line| line == "/compact keep the plan");
}

#[test]
fn it_is_cleared_by_its_own_command() {
    let sprocket = Sprocket::running();
    ok(&sprocket.muster(&["pane", "clear", "--pane", "p1"]));
    sprocket.until_heard("its clear line to be typed", |line| line == "/clear");
}

#[test]
fn it_comes_back_in_its_session_after_a_daemon_restart() {
    let mut sprocket = Sprocket::started(&[("MUSTER_DAEMON_RESUME_KEPT_MS", "3600000")]);
    sprocket.daemon.run_agent_with_arguments("p1", "--model opus");
    sprocket.hook("--session-id s-9");
    let state = sprocket.daemon.root().join("daemon.state.json");
    until(
        "the state file to hold the session",
        || std::fs::read_to_string(&state).unwrap_or_default().contains("s-9"),
        (),
    );

    muster_harness::requests::expect(
        &mut sprocket.control,
        muster_harness::requests::session(proto::session_request::Request::Stop(
            proto::session_request::Stop {},
        )),
        proto::Outcome::Done,
    );
    sprocket.daemon.wait_for_exit();
    sprocket.daemon.restart();
    sprocket.control = sprocket.daemon.connect();

    let command = until_some("p1 to come back running its agent", || {
        snapshot(&mut sprocket.control)
            .panes
            .into_iter()
            .find(|pane| pane.pane == "p1")
            .and_then(|pane| pane.command)
    });
    assert!(command.ends_with(&format!("{ID} --model opus --resume s-9")), "{command:?}");
    sprocket.daemon.until_agent("p1", proto::AgentState::Idle);
    // What the manifest's resume command handed the fake, not only what the daemon meant it to.
    let args = std::fs::read_to_string(sprocket.daemon.root().join("home/fake-agent-args"))
        .expect("the fake wrote down its arguments");
    assert_eq!(args.trim_end(), "--model opus --resume s-9");
}

/// An agent that ended a turn without reporting has an adapter that could report and does not.
/// The daemon knows that of any harness; what `muster window` makes of it comes from the
/// compiled adapter catalog, which knows only the bundled ids.
#[test]
fn a_silent_adapter_is_said_to_be_silent() {
    use proto::AgentState::{Idle, Working};
    let mut sprocket = Sprocket::running();
    sprocket.daemon.set_agent_state("p1", Working);
    sprocket.daemon.set_agent_state("p1", Idle);
    until(
        "the daemon to call p1's adapter silent",
        || sprocket.record().adapter() == proto::Adapter::Silent,
        (),
    );
    // Read outside the wrapper, so a window that cannot answer or a pane it does not list fails
    // the test rather than passing for the failure the card names.
    let p1 = sprocket.p1();
    waits_on(
        "a_3B65FEz8P",
        "adapter standing asks the compiled catalog (muster_core::harnesses::standing), so an \
         unknown id reads none",
        || assert_eq!(p1["adapter"], "silent", "{p1}"),
    );
}
