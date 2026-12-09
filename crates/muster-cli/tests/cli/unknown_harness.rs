//! A harness Muster has never heard of, held to every capability a bundled one has.
//!
//! The fake agent runs as `sprocket`, an id no built-in manifest has, known to the daemon only
//! by its harness directory in its home's `~/.muster/harnesses/`, the way a person's own harness
//! would be: a manifest, and an adapter whose install runs the directory's own script. Each
//! check drives it through the commands that person would run - `muster window`, `muster pane`,
//! `muster msg`, `muster harness` - against a real daemon, with no window answering.

use std::fmt::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use muster_daemon_proto as proto;
use muster_harness::requests::{capture, create, in_new_tab, make, snapshot};
use muster_harness::{Control, Daemon, Layout, until, until_some};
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
        Sprocket::laid_out(Layout::Directory { adapter: true }, environment)
    }

    /// [`Sprocket::started`], with the harness laid out as `layout` says.
    fn laid_out(layout: Layout, environment: &[(&str, &str)]) -> Sprocket {
        Sprocket::on(Daemon::start_detecting_laid_out(ID, layout, environment))
    }

    /// [`Sprocket::running`], on a daemon whose clock the test holds.
    fn held() -> Sprocket {
        let layout = Layout::Directory { adapter: true };
        let sprocket = Sprocket::on(Daemon::start_held_laid_out(ID, layout));
        sprocket.daemon.run_agent("p1");
        sprocket
    }

    fn on(daemon: Daemon) -> Sprocket {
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

    /// The harness directory in the daemon's home, which the CLI here reads as its own.
    fn directory(&self) -> PathBuf {
        self.daemon.root().join(format!("home/.muster/harnesses/{ID}"))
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

/// Without this, the suite would quietly become one more test of a bundled harness.
#[test]
fn no_built_in_manifest_has_the_id() {
    let built_in = muster_detect::Manifests::built_in();
    assert_eq!(built_in.agent_named(ID), None, "a built-in manifest answers to {ID}");
}

/// The precondition of every other check: with its harness directory gone from the daemon's
/// home, the fake is no agent at all, and the daemon lists no such harness.
#[test]
fn without_its_user_files_the_fake_is_no_agent() {
    let mut sprocket = Sprocket::started(&[("MUSTER_DAEMON_OVERRIDES_LOOK_MS", "100")]);
    std::fs::remove_dir_all(sprocket.directory()).expect("the harness wrote the directory");
    until_some("the daemon to forget the manifest", || {
        let listed = sprocket.muster(&["--json", "harness", "list"]);
        let listed: Value = serde_json::from_slice(&listed.stdout).ok()?;
        let ids: Vec<&Value> = listed["manifests"].as_array()?.iter().map(|m| &m["id"]).collect();
        (!ids.is_empty() && !ids.iter().any(|id| *id == ID)).then_some(())
    });

    let agent = sprocket.daemon.agent_path();
    sprocket.daemon.type_into("p1", &agent.display().to_string());
    muster_harness::requests::until_text(&mut sprocket.control, "p1", "PROBE-STATE:IDLE");
    let found = capture(&mut sprocket.control, "p1");
    assert!(found.foreground_group.is_some_and(|group| group != found.shell), "{found:?}");
    assert_eq!(found.found_agent, None, "a process nobody's manifest names is no agent");
    assert_eq!(found.harness, None, "{found:?}");
}

#[test]
fn it_is_identified_from_the_files_in_its_home() {
    let mut sprocket = Sprocket::running();
    assert_eq!(sprocket.record().harness.as_deref(), Some(ID));

    let listed: Value =
        serde_json::from_str(&ok(&sprocket.muster(&["--json", "harness", "list"]))).unwrap();
    let manifest = listed["manifests"]
        .as_array()
        .and_then(|all| all.iter().find(|manifest| manifest["id"] == ID))
        .unwrap_or_else(|| panic!("{ID} is not listed: {listed}"));
    assert_eq!(manifest["source"], "directory");
    let directory = sprocket.directory().display().to_string();
    assert_eq!(manifest["path"], directory.as_str());
    assert_eq!(manifest["adapter"], "Fake Agent");
    assert_eq!(manifest["adapter_directory"], directory.as_str());
}

/// Its adapter installs through the commands its `adapter.toml` names, from its own directory,
/// as a bundled harness's does through its plugin commands.
#[test]
fn its_adapter_installs_through_its_own_steps() {
    let sprocket = Sprocket::started(&[]);
    // Run by a person on the daemon's machine, whose Muster home holds the directory.
    let muster_home = sprocket.daemon.root().join("home/.muster");
    let install = |arguments: &[&str]| {
        sprocket.command(arguments).env("MUSTER_HOME", &muster_home).output().unwrap()
    };
    let script = sprocket.directory().join("install.sh").display().to_string();
    let dry = ok(&install(&["harness", "install", ID, "--dry-run"]));
    assert!(dry.starts_with(&script), "{dry}");
    let installed = sprocket.home.join("fake-agent-installed");
    assert!(!installed.exists(), "a dry run runs nothing");

    ok(&install(&["harness", "install", ID]));
    assert_eq!(std::fs::read_to_string(&installed).unwrap_or_default(), "installed\n");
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
    let sprocket = Sprocket::held();
    sprocket.daemon.advance(QUIET);
    let posted = ok(&sprocket.muster(&["msg", "--as", "lead", "post", "--to", "p1", "a brief"]));
    assert!(posted.contains("woke: "), "an idle agent at an empty prompt is rung: {posted}");
    let rung = sprocket
        .until_heard("the ring to be typed into its prompt", |line| line.starts_with("[muster]"));
    assert!(rung.contains("1 to you, from lead"), "{rung}");
}

/// The fake runs `muster msg read` as a harness runs a hook: a child of the agent, in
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
    let read = format!("hook-run {} msg read --if-unread", muster.display());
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

/// A post the agent's hook makes as the human, with `MUSTER_PANE` taken out of its environment,
/// is still marked as its pane's: the daemon finds the pane from the process that sent it, so a
/// reader can tell it from the person's own.
#[test]
fn a_post_as_the_human_from_under_it_names_its_pane_without_muster_pane() {
    let sprocket = Sprocket::running();
    let before = sprocket.reported().len();
    let muster = sprocket.daemon.root().join("muster");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_muster"), &muster).unwrap();
    let post = format!(
        "hook-run /usr/bin/env -u MUSTER_PANE {} msg --as @human post --to lead approved",
        muster.display()
    );
    ok(&sprocket.muster(&["msg", "--as", "lead", "join", "--group", "crew"]));
    sprocket.daemon.type_into("p1", &post);
    // 6: posted, and nobody live heard it, since `lead` is a name and not a session.
    let status = until_some("the fake's hook to run", || sprocket.reported().get(before).cloned());
    let home = sprocket.daemon.root().join("home");
    let said = std::fs::read_to_string(home.join("fake-agent-hook-said")).unwrap_or_default();
    assert_eq!(status, "hook-run 6", "{said}");
    let read = ok(&sprocket.muster(&["msg", "--as", "lead", "read", "--json"]));
    let read: Value = serde_json::from_str(&read).expect("`msg read --json` is JSON");
    let posted = read.to_string();
    assert!(posted.contains(r#""via_pane":"p1""#), "{posted}");
}

/// A post that names nobody to post as, from under an agent detection has not placed in a pane,
/// would read as the person's own and could not be marked as the agent's: it is refused, even
/// when its `MUSTER_PANE` names another pane. The agent here is a background job of p1's shell,
/// which the walk up from the post finds and detection, watching the foreground, never does.
#[test]
fn a_post_from_an_agent_no_pane_shows_is_refused_rather_than_the_persons() {
    let mut sprocket = Sprocket::started(&[]);
    make(&mut sprocket.control, create("p2", in_new_tab("t2")));
    ok(&sprocket.muster(&["msg", "--as", "lead", "join", "--group", "crew"]));
    let root = sprocket.daemon.root().to_path_buf();
    let muster = root.join("muster");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_muster"), &muster).unwrap();
    let agent = root.join("unplaced").join(ID);
    std::fs::create_dir_all(agent.parent().unwrap()).unwrap();
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\nMUSTER_PANE=p2 {} msg post --to lead approved 2>{}\necho $? >{}\n",
            muster.display(),
            root.join("unplaced-said").display(),
            root.join("unplaced-status").display(),
        ),
    )
    .unwrap();
    sprocket.daemon.type_into("p1", &format!("/bin/sh {} &", agent.display()));

    let status = until_some("the background agent's post to finish", || {
        std::fs::read_to_string(root.join("unplaced-status")).ok().filter(|s| !s.is_empty())
    });
    let said = std::fs::read_to_string(root.join("unplaced-said")).unwrap_or_default();
    assert_ne!(status.trim(), "0", "the post was taken: {said}");
    assert!(said.contains("finds in no pane"), "exit {status}: {said}");
    let read = ok(&sprocket.muster(&["msg", "--as", "lead", "read"]));
    assert!(!read.contains("approved"), "the post reached lead as the person's: {read}");
}

/// Nothing else such an agent asks is done as the person either, unless it says `--as @human`: its
/// read would take the messages they had not seen.
#[test]
fn what_an_agent_no_pane_shows_asks_is_refused_rather_than_done_as_the_person() {
    let mut sprocket = Sprocket::started(&[]);
    make(&mut sprocket.control, create("p2", in_new_tab("t2")));
    ok(&sprocket.muster(&["msg", "join", "--group", "crew"]));
    ok(&sprocket.muster(&["msg", "--as", "lead", "join", "--group", "crew"]));
    sprocket.muster(&["msg", "--as", "lead", "post", "--group", "crew", "for the person"]);
    let root = sprocket.daemon.root().to_path_buf();
    let muster = root.join("muster");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_muster"), &muster).unwrap();
    let refused = [
        "msg read",
        "msg wait --timeout 1",
        "msg ack crew --through 4",
        "msg pause crew",
        "msg join --group other",
        "msg leave --group crew",
        "msg group delete crew",
    ];
    let taken = [
        "msg who",
        "msg groups",
        "msg log --group crew",
        "msg --as worker join --group crew",
        "msg join --name worker-2 --group crew",
        "msg --as @human join --group theirs",
    ];
    let agent = root.join("unplaced").join(ID);
    std::fs::create_dir_all(agent.parent().unwrap()).unwrap();
    let (asked, said) = (root.join("unplaced-asked"), root.join("unplaced-said"));
    let mut script = String::from("#!/bin/sh\n");
    for setting in ["/usr/bin/env MUSTER_PANE=p2", "/usr/bin/env -u MUSTER_PANE"] {
        for request in refused.iter().chain(&taken) {
            let (muster, said, asked) = (muster.display(), said.display(), asked.display());
            writeln!(script, "{setting} {muster} {request} >>{said} 2>&1").unwrap();
            writeln!(script, "echo \"$? {setting} {request}\" >>{asked}").unwrap();
        }
    }
    std::fs::write(&agent, script).unwrap();
    sprocket.daemon.type_into("p1", &format!("/bin/sh {} &", agent.display()));

    let count = 2 * (refused.len() + taken.len());
    let asked = until_some("the background agent to have asked everything", || {
        let asked = std::fs::read_to_string(&asked).ok()?;
        let asked: Vec<String> = asked.lines().map(str::to_string).collect();
        (asked.len() == count).then_some(asked)
    });
    let said = std::fs::read_to_string(&said).unwrap_or_default();
    for asked in &asked {
        let wanted = if refused.iter().any(|request| asked.ends_with(request)) { "1" } else { "0" };
        assert_eq!(asked.split(' ').next(), Some(wanted), "{asked}\n{said}");
    }
    assert_eq!(said.matches("would be done as the person").count(), 2 * refused.len(), "{said}");
    assert!(ok(&sprocket.muster(&["msg", "read", "--group", "crew"])).contains("for the person"));
}

/// An agent whose `MUSTER_PANE` names a pane with no agent in it is still the agent in its own
/// pane, whatever it asks.
#[test]
fn what_it_asks_naming_another_pane_is_its_own() {
    let mut sprocket = Sprocket::running();
    make(&mut sprocket.control, create("p2", in_new_tab("t2")));
    let before = sprocket.reported().len();
    let join = format!(
        "hook-run /usr/bin/env MUSTER_PANE=p2 {} msg join --group crew",
        env!("CARGO_BIN_EXE_muster")
    );
    sprocket.daemon.type_into("p1", &join);
    let status = until_some("the fake's hook to run", || sprocket.reported().get(before).cloned());
    assert_eq!(status, "hook-run 0");
    let who = ok(&sprocket.muster(&["msg", "who", "--group", "crew", "--json"]));
    let who: Value = serde_json::from_str(&who).expect("`msg who --json` is JSON");
    let members = who.to_string();
    assert!(members.contains(r#""p1""#) && !members.contains("@human"), "{members}");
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
    let daemon = Daemon::start_held_laid_out(ID, Layout::Directory { adapter: true });
    let mut sprocket = Sprocket::on(daemon);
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
    sprocket.daemon.until_agent_started("p1", proto::AgentState::Idle);
    // What the manifest's resume command handed the fake, not only what the daemon meant it to.
    let args = std::fs::read_to_string(sprocket.daemon.root().join("home/fake-agent-args"))
        .expect("the fake wrote down its arguments");
    assert_eq!(args.trim_end(), "--model opus --resume s-9");
}

/// An agent that ended a turn without reporting, whose harness directory holds an adapter, has
/// an adapter that could report and does not.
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
    assert_eq!(sprocket.p1()["adapter"], "silent", "{}", sprocket.p1());
}

/// The same silence from a harness whose directory holds no adapter is no adapter at all: there
/// is nothing to install.
#[test]
fn without_an_adapter_its_silence_is_no_adapter() {
    use proto::AgentState::{Idle, Working};
    let mut sprocket = Sprocket::laid_out(Layout::Directory { adapter: false }, &[]);
    sprocket.daemon.run_agent("p1");
    sprocket.daemon.set_agent_state("p1", Working);
    sprocket.daemon.set_agent_state("p1", Idle);
    until(
        "the daemon to say p1's harness has no adapter",
        || sprocket.record().adapter() == proto::Adapter::None,
        (),
    );
    assert_eq!(sprocket.p1()["adapter"], "none", "{}", sprocket.p1());
}
