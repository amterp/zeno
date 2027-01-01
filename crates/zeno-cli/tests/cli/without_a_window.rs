//! The pane verbs with no window answering: `zeno window`, `pane read`, `pane send` and
//! `pane wait`, answered by the daemon holding the panes, as they are on a devenv nothing
//! forwards a window to, or in a pane whose window has quit. The real binary against a real
//! daemon built from this commit, with `$ZENO_SOCKET` naming a window that is not there.
//!
//! The child's environment is cleared for the reason `driving_a_window.rs` gives: this suite runs
//! inside Zeno, and an inherited `ZENO_SOCKET` is the developer's own window.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};

use prost::Message;
use serde_json::{Value, json};
use zeno::proto::{OpenWindow, Request, Response, Startup, request, response};
use zeno_daemon_proto::{self as proto, session_request};
use zeno_harness::requests::{
    among_helpers, beside, close_request, close_with_idle_helpers, create, expect, helper,
    in_new_tab, make, pane, read_text, running_core_actions_request, session, snapshot, until_deaf,
    until_text,
};
use zeno_harness::{Daemon, PATIENCE, until_some};

/// Where a caller finds itself: a daemon, and a window it was told about that has gone.
struct Here {
    daemon: Daemon,
    /// `$ZENO_SOCKET`: nothing listens on it.
    window: String,
    /// `$ZENO_HOME`, with no window's socket in its state directory.
    home: PathBuf,
}

impl Here {
    fn new(daemon: Daemon) -> Here {
        let home = daemon.root().join("no-window-here");
        Here::at(daemon, home)
    }

    /// [`Here::new`], with the daemon's own `$ZENO_HOME`, for a test of what both read there.
    fn at_the_daemons_home(daemon: Daemon) -> Here {
        let home = daemon.root().join("home/.zeno");
        Here::at(daemon, home)
    }

    fn at(daemon: Daemon, home: PathBuf) -> Here {
        std::fs::create_dir_all(home.join("state")).unwrap();
        let window = daemon.root().join("quit.sock").to_string_lossy().into_owned();
        Here { daemon, window, home }
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeno"));
        command
            .args(arguments)
            .env_clear()
            .env("HOME", &self.home)
            .env("ZENO_HOME", &self.home)
            .env("ZENO_SOCKET", &self.window)
            .env("ZENO_DAEMON_SOCKET", self.daemon.socket_path())
            .stdin(Stdio::null());
        command
    }

    fn zeno(&self, arguments: &[&str]) -> Output {
        self.command(arguments).output().expect("the zeno binary runs")
    }

    fn spawned(&self, arguments: &[&str]) -> Child {
        self.command(arguments)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the zeno binary runs")
    }
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim_end().to_string()
}

fn complained(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim_end().to_string()
}

#[track_caller]
fn ok(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(0), "{}", complained(output));
    said(output)
}

#[track_caller]
fn refused_with(output: &Output, code: i32) -> String {
    assert_eq!(output.status.code(), Some(code), "{}\n{}", said(output), complained(output));
    complained(output)
}

/// A daemon holding a shell in `p1` in tab `t1`, and the fake agent in `p2` and `p3` beside it.
fn panes() -> Here {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    for pane in ["p2", "p3"] {
        make(&mut control, create(pane, beside("p1", proto::Side::Right)));
    }
    for pane in ["p2", "p3"] {
        daemon.run_agent(pane);
    }
    until_text(&mut control, "p1", "$");
    Here::new(daemon)
}

/// A daemon that looks at a person's harness directories ten times a second.
fn looking_often() -> Daemon {
    Daemon::start_detecting_with(&[("ZENO_DAEMON_OVERRIDES_LOOK_MS", "100")])
}

/// Writes a harness directory for `sprocket` whose adapter checks the copy it keeps, in the
/// person's harness directories, and returns it. Its `adapter.toml` last, so the daemon never
/// loads that adapter without the rest of its files.
fn sprocket_keeping_a_copy(here: &Here) -> PathBuf {
    let directory = here.home.join("harnesses/sprocket");
    std::fs::create_dir_all(directory.join("helpers")).unwrap();
    std::fs::create_dir_all(directory.join("plugin")).unwrap();
    std::fs::write(directory.join("plugin/hooks.json"), "{}").unwrap();
    std::fs::write(
        directory.join("manifest.toml"),
        "id = \"sprocket\"\nversion = \"1\"\nmin_engine_version = 1\n\n[[rules]]\nid = \"t\"\n\
         state = \"working\"\ncontains = [\"sprocket\"]\n",
    )
    .unwrap();
    for helper in ["differs", "refresh"] {
        let path = directory.join("helpers").join(helper);
        zeno_harness::write_local_script(&path, "exit 0\n");
    }
    let helped = "contract = 1\nname = \"Sprocket\"\n[helpers]\n\
                  differs = \"{dir}/helpers/differs\"\nrefresh = \"{dir}/helpers/refresh\"\n";
    std::fs::write(directory.join("adapter.toml"), helped).unwrap();
    directory
}

/// Waits until `zeno window` says `note`, or says it no longer when not `saying`.
#[track_caller]
fn until_the_window(here: &Here, note: &str, saying: bool) {
    until_some(&format!("the window to say {note:?}: {saying}"), || {
        let said = ok(&here.zeno(&["window"]));
        (said.contains(note) == saying).then_some(())
    });
}

/// A harness directory's copy is said from its last check, and only while the directory in use
/// still checks its copy: advice to refresh one that cannot be refreshed would be refused.
#[test]
fn a_window_says_a_harness_directory_s_copy_differs_only_while_it_can_be_refreshed() {
    let here = Here::at_the_daemons_home(looking_often());
    let directory = sprocket_keeping_a_copy(&here);
    let checks = here.home.join("state/adapter-copies");
    std::fs::create_dir_all(&checks).unwrap();
    std::fs::write(
        checks.join("sprocket.json"),
        json!({
            "harness": "sprocket", "name": "Sprocket", "directory": directory, "copy": "differs",
            "fingerprint": "", "checked_at_ms": 0
        })
        .to_string(),
    )
    .unwrap();
    let note = "Sprocket's copy of Zeno's adapter differs from this Zeno's: zeno harness \
                refresh sprocket";
    until_the_window(&here, note, true);

    std::fs::write(directory.join("adapter.toml"), "contract = 1\nname = \"Sprocket\"\n").unwrap();
    until_the_window(&here, "Sprocket's", false);
}

/// A copy checked as matching says nothing, until a file of its harness directory changes, one
/// the detection loader never reads included: the daemon loads the directory again, and the
/// revision it publishes is no longer the one the copy was checked against.
#[test]
fn a_window_says_a_matching_copy_is_unchecked_once_its_adapter_changes() {
    let here = Here::at_the_daemons_home(looking_often());
    let directory = sprocket_keeping_a_copy(&here);
    let refreshed = ok(&here.zeno(&["harness", "refresh", "sprocket"]));
    assert!(refreshed.contains("matches this Zeno's"), "{refreshed}");
    until_some("the daemon to load sprocket's adapter", || {
        let listed: Value =
            serde_json::from_str(&ok(&here.zeno(&["--json", "harness", "list"]))).unwrap();
        let manifests = listed["manifests"].as_array()?;
        let sprocket = manifests.iter().find(|manifest| manifest["id"] == json!("sprocket"))?;
        (sprocket["adapter"] == json!("Sprocket")).then_some(())
    });
    assert!(!ok(&here.zeno(&["window"])).contains("Sprocket's"), "the copy matches");

    std::fs::write(directory.join("plugin/hooks.json"), "{\"edited\": true}").unwrap();
    let note = "Sprocket's adapter changed since its copy was checked: zeno harness refresh \
                sprocket";
    until_the_window(&here, note, true);
}

#[test]
fn with_no_window_the_daemon_lists_reads_types_into_and_waits_on_its_panes() {
    let here = panes();

    let callsign = callsign_of(&here, "p2");
    let socket_with_callsign = here.daemon.root().join(format!("{callsign}.sock"));
    std::os::unix::fs::symlink(here.daemon.socket_path(), &socket_with_callsign).unwrap();
    let listed = ok(&here
        .command(&["window"])
        .env("ZENO_DAEMON_SOCKET", &socket_with_callsign)
        .output()
        .expect("the zeno binary runs"));
    assert!(
        listed.starts_with("no window answered; the zeno-daemon at")
            && listed.contains(&socket_with_callsign.display().to_string()),
        "the listing has to say which daemon answered, so nobody reads it as a window's:\n{listed}"
    );
    assert!(!listed.contains("(off screen)"), "with no window, nothing is off screen:\n{listed}");
    let text = listed;

    let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
    // Rows lead with each pane's callsign, which is what a reader types back.
    assert!(text.contains("t1"), "{text}");
    for pane in listed["panes"].as_array().expect("a list of panes") {
        let callsign = pane["callsign"].as_str().expect("every pane is drawn a callsign");
        pane_row(&text, callsign);
    }
    assert_eq!(listed["answered_by"], json!("daemon"), "{listed}");
    let p2 = listed["panes"].as_array().unwrap().iter().find(|pane| pane["pane"] == json!("p2"));
    let p2 = p2.unwrap_or_else(|| panic!("p2 is listed: {listed}"));
    assert_eq!((&p2["tab"], &p2["state"]), (&json!("t1"), &json!("idle")), "{listed}");
    the_daemon_says_since_when(&here, p2, &text);
    a_pane_is_marked_unread_by_the_daemon(&here);
    the_layout_is_the_daemons_trees(&here);

    ok(&here.zeno(&["pane", "send", "--pane", "p1", "--enter", "--confirm", "echo typed-in"]));
    let mut control = here.daemon.connect();
    until_text(&mut control, "p1", "typed-in\n");
    let read = ok(&here.zeno(&["pane", "read", "--pane", "p1"]));
    assert!(read.contains("echo typed-in"), "the read shows what the pane printed:\n{read}");
    let last: Value = serde_json::from_str(&ok(
        &here.zeno(&["--json", "pane", "read", "--pane", "p1", "--rows", "1"])
    ))
    .unwrap();
    assert_eq!((&last["rows"], &last["truncated"]), (&json!(1), &json!(true)), "{last}");

    panes_are_reached_by_their_words(&here);
    a_wait_ends_when_the_agent_gets_there(&here);
    a_wait_on_context_ends_when_the_agent_says_it(&here);
    a_compaction_is_asked_of_the_daemon(&here);
    a_send_into_a_prompt_holding_a_draft_is_refused(&here);
    a_watch_prints_each_change(&here);
    a_wait_on_a_pane_that_closes_is_refused(&here);
    a_send_the_pane_never_shows_is_refused(&here);
    keys_are_pressed_without_a_window(&here);
    a_line_the_agent_took_and_repainted_is_unanswered(&here);
    a_wait_on_an_agent_that_stops_reading_is_refused(&here);
    hiding_and_quiet_are_asked_of_the_daemon(&here);
    ok(&here.zeno(&["pane", "send", "--pane", "p1", "--enter", "--confirm", "echo after-hiding"]));
    an_agent_is_restarted_by_the_daemon(&here);
    panes_are_made_renamed_and_closed_by_the_daemon(&here);
    a_closed_pane_is_reopened_by_the_daemon(&here);
    helpers_are_made_by_the_daemon(&here);
    prompts_are_held_by_the_daemon(&here);

    let refused = refused_with(&here.zeno(&["pane", "read"]), 1);
    assert!(refused.contains("--pane"), "with no window there is no keyboard's pane:\n{refused}");
    let refused = refused_with(&here.zeno(&["pane", "read", "--pane", "p9nobody"]), 1);
    assert!(refused.contains("no pane called p9nobody"), "{refused}");
    // A shell, whose agent never went to work: the daemon was asked for the turn, and said so.
    let refused = refused_with(&here.zeno(&["pane", "read", "--pane", "p1", "--turn"]), 1);
    assert!(refused.contains("no turn has started"), "{refused}");
}

/// Every pane goes by a word its daemon drew until somebody names it, and with no window the CLI
/// reads that word against the daemon's own panes wherever it takes a pane's id.
fn panes_are_reached_by_their_words(here: &Here) {
    let (p1, p2) = (callsign_of(here, "p1"), callsign_of(here, "p2"));

    ok(&here.zeno(&["pane", "send", "--pane", &p1, "--enter", "--confirm", "echo by-word"]));
    until_text(&mut here.daemon.connect(), "p1", "by-word\n");
    let read = ok(&here.zeno(&["pane", "read", "--pane", &p1]));
    assert!(read.contains("echo by-word"), "{read}");
    let waited = ok(&here.zeno(&["pane", "wait", "--pane", &p2, "--until", "idle,done"]));
    assert!(waited.starts_with("p2  "), "the wait answers for the pane by its id: {waited}");

    let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
    let row = listed["panes"].as_array().unwrap().iter().find(|pane| pane["pane"] == json!("p2"));
    let row = row.unwrap_or_else(|| panic!("p2 is listed: {listed}"));
    assert_eq!(row["callsign"], json!(p2), "{listed}");
    assert!(row.get("name").is_none(), "{listed}");
    assert!(row["label"].as_str().is_some_and(|label| label.starts_with(&p2)), "{listed}");
}

/// A first prompt read from a file here, and a send held until the agent is idle, are both
/// handed to the daemon, which types each once the agent is idle at an empty prompt.
fn prompts_are_held_by_the_daemon(here: &Here) {
    let brief = here.daemon.root().join("brief.md");
    std::fs::write(&brief, "first prompt from a file\n").unwrap();
    let agent = here.daemon.agent_path();
    let made = made_id(
        here,
        &[
            "--pane",
            "p1",
            "--run",
            &agent.display().to_string(),
            "--prompt-file",
            &brief.display().to_string(),
        ],
    );
    let heard = |line: &str| {
        let heard = here.daemon.root().join("home/fake-agent-heard");
        let line = line.to_string();
        until_some(&format!("the agent in {made} to read {line:?}"), || {
            let heard = std::fs::read_to_string(&heard).ok()?;
            heard.lines().any(|heard| heard == line).then_some(())
        });
    };
    heard("first prompt from a file");

    // A pane holds one prompt at a time, and the first is held until the daemon has seen the
    // agent take it, a moment after the agent read it.
    until_some("the first prompt to be seen taken", || {
        let ran = here.zeno(&["pane", "send", "--pane", &made, "--when-idle", "a held send"]);
        if ran.status.success() {
            return Some(());
        }
        let refused = complained(&ran);
        assert!(refused.contains("already has a line waiting"), "{refused}");
        None
    });
    heard("a held send");

    let refused =
        refused_with(&here.zeno(&["pane", "send", "--pane", "p1", "--when-idle", "to a shell"]), 1);
    assert!(refused.contains("runs no agent"), "{refused}");
}

/// The id of the pane `pane new` makes with `args`, which a request straight to the daemon needs:
/// its plain output is the callsign.
fn made_id(here: &Here, args: &[&str]) -> String {
    let said = ok(&here.zeno(&[&["--json", "pane", "new"][..], args].concat()));
    let said: Value = serde_json::from_str(&said).unwrap();
    said["pane"].as_str().unwrap_or_else(|| panic!("no pane: {said}")).to_string()
}

#[test]
fn pane_and_canvas_commands_can_exclude_their_panes_from_the_sidebar() {
    let here = Here::new(Daemon::start_built());
    let terminal = made_id(&here, &["--no-sidebar"]);
    let source = here.home.join("notes.md");
    std::fs::write(&source, "Notes").unwrap();
    let canvas = ok(&here.zeno(&[
        "--json",
        "canvas",
        "open",
        "--tab",
        "--no-sidebar",
        source.to_str().unwrap(),
    ]));
    let canvas: Value = serde_json::from_str(&canvas).unwrap();
    let canvas = canvas["pane"].as_str().expect("the canvas's ID");
    let held = snapshot(&mut here.daemon.connect());
    for id in [terminal.as_str(), canvas] {
        let record = held.panes.iter().find(|pane| pane.pane == id).unwrap();
        assert_eq!(record.show_in_sidebar, Some(false));
    }
}

#[test]
fn a_pane_is_made_from_a_type_and_its_arguments() {
    let types = [("ZENO_DAEMON_TEST_TYPES", "1")];
    let here = Here::new(Daemon::start_with(zeno_harness::built_daemon(), &types));
    let made = made_id(&here, &["--type", "test.row", "text=a = b"]);
    let held = snapshot(&mut here.daemon.connect());
    let pane = held.panes.iter().find(|pane| pane.pane == made).unwrap();
    assert_eq!(pane.r#type.as_ref().unwrap().name, "test.row");

    for (args, saying) in [
        (&["--type", "test.row", "text"][..], "NAME=VALUE"),
        (&["--type", "test.row", "text=a", "text=b"][..], "takes one string"),
        (&["--type", "test.row"][..], "needs `text`"),
        (&["--type", "no.such"][..], "no.such"),
        (&["--type", "test.row", "text=a", "--run", "top"][..], "no command"),
    ] {
        let why = refused_with(&here.zeno(&[&["pane", "new"][..], args].concat()), 1);
        assert!(why.contains(saying), "{args:?}: {why}");
    }
    refused_with(&here.zeno(&["pane", "new", "text=a"]), 2);
    refused_with(&here.zeno(&["pane", "new", "--type", "", "text=a"]), 2);

    let wait = ["pane", "wait", "--pane", &made, "--until", "idle", "--timeout", "5"];
    let why = refused_with(&here.zeno(&[&wait[..], &["--no-window"]].concat()), 1);
    assert!(why.contains("no program runs in it"), "{why}");
    assert!(why.contains("zeno pane next-event"), "{why}");
}

/// The app has the question on a screen, and the pane is `blocked` to a program that asks the
/// daemon, whatever the pane's own program does.
#[test]
fn a_pane_whose_type_asks_the_person_is_blocked_and_says_why() {
    use proto::control_message::Message;

    let types = [("ZENO_DAEMON_TEST_TYPES", "1")];
    let here = Here::new(Daemon::start_with(zeno_harness::built_daemon(), &types));
    let pane = made_id(&here, &["--type", "test.asks"]);
    let mut app = here.daemon.connect();
    expect(&mut app, running_core_actions_request(true), proto::Outcome::Done);
    let call = ["pane", "call", &pane, "input", "title=What name?"];
    let program = here.command(&call).stdout(Stdio::piped()).spawn().unwrap();
    let Some(Message::PaneQuestion(asked)) = app.next_pane_question(PATIENCE) else {
        panic!("no question came")
    };
    let id = asked.prompt.unwrap().id;
    let taken = proto::PaneQuestionTaken { id, shown: true };
    let taken = session(session_request::Request::PaneQuestionTaken(taken));
    expect(&mut app, taken, proto::Outcome::Done);

    ok(&here.zeno(&["pane", "wait", "--pane", &pane, "--until", "blocked", "--timeout", "10"]));
    let shown = ok(&here.zeno(&["window"]));
    assert!(shown.contains("test.asks asks: What name?"), "{shown}");
    let shown: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
    assert!(shown.to_string().contains(r#""title":"What name?""#), "{shown}");

    let answered = proto::AnswerPluginPrompt {
        id,
        answer: Some("Ada".into()),
        ..proto::AnswerPluginPrompt::default()
    };
    let answered = session(session_request::Request::AnswerPluginPrompt(answered));
    expect(&mut app, answered, proto::Outcome::Done);
    assert_eq!(ok(&program.wait_with_output().unwrap()), "Ada");
    let shown = ok(&here.zeno(&["window"]));
    assert!(!shown.contains("asks:"), "{shown}");
}

/// The fields a type makes public are read, and waited on, with no window. `test.row` keeps in
/// `opens` how many times its code was started.
#[test]
fn a_pane_is_used_by_what_its_type_declares() {
    let types = [("ZENO_DAEMON_TEST_TYPES", "1")];
    let here = Here::new(Daemon::start_with(zeno_harness::built_daemon(), &types));
    let row = made_id(&here, &["--type", "test.row", "text=a"]);
    let shell = made_id(&here, &[]);

    let described = ok(&here.zeno(&["pane", "describe", &row]));
    assert!(
        described.contains("test.row (local)") && described.contains("text  string"),
        "{described}"
    );
    let described = ok(&here.zeno(&["pane", "describe", &shell]));
    assert!(described.contains("no fields, methods or events"), "{described}");

    until_some("the type to start", || {
        (ok(&here.zeno(&["pane", "get", &row])) == "opens  1").then_some(())
    });
    assert_eq!(ok(&here.zeno(&["pane", "get", &row, "opens"])), "1");
    let held: Value =
        serde_json::from_str(&ok(&here.zeno(&["pane", "get", &row, "--json"]))).unwrap();
    assert_eq!(held["fields"], json!({ "opens": 1 }));
    let now = held["revision"].as_str().unwrap();
    let why = refused_with(&here.zeno(&["pane", "get", &row, "closes"]), 1);
    assert!(why.contains("it has opens"), "{why}");

    let list = made_id(&here, &["--type", "test.list"]);
    let read = ["pane", "items", &list, "--from", "2", "--limit", "2"];
    let printed = until_some("the list to be drawn", || {
        let ran = here.zeno(&read);
        ran.status.success().then(|| ok(&ran))
    });
    let next = "9997 more follow. Read on with --from 4.";
    assert_eq!(printed, format!("{{\"name\":\"item 2\"}}\n{{\"name\":\"item 3\"}}\n{next}"));
    let why = refused_with(&here.zeno(&["pane", "items", &shell]), 1);
    assert!(why.contains("shows no list"), "{why}");

    let counter = made_id(&here, &["--type", "test.counter"]);
    let add = |given: &[&str]| here.zeno(&[&["pane", "call", &counter, "add"], given].concat());
    assert_eq!(ok(&add(&["by=2", "--operation", "first"])), "2");
    assert_eq!(ok(&add(&["by=2", "--operation", "first"])), "2");
    let returned: Value = serde_json::from_str(&ok(&add(&["--json"]))).unwrap();
    assert_eq!(returned["result"], json!(3));
    let files = ["pane", "call", &counter, "files", "files=/tmp/../a", "files=b"];
    let files: Value = serde_json::from_str(&ok(&here.zeno(&files))).unwrap();
    let [first, second] = files.as_array().unwrap().as_slice() else { panic!("{files}") };
    assert_eq!((&first["path"], &first["daemon"]), (&json!("/a"), &second["daemon"]));
    assert!(second["path"].as_str().is_some_and(|path| path.ends_with("/b")), "{second}");
    let rooted = made_id(&here, &["--type", "test.row", "text=a", "root=/srv/repo/"]);
    let root = ["pane", "get", &rooted, "root"];
    let root = until_some("the pane to keep its file", || {
        serde_json::from_slice::<Value>(&here.zeno(&root).stdout).ok()
    });
    assert_eq!((&root["path"], &root["daemon"]), (&json!("/srv/repo"), &first["daemon"]));
    let away = ["pane", "new", "--type", "test.row", "text=a", "root=nowhere:/a"];
    let why = refused_with(&here.zeno(&away), 1);
    assert!(why.contains("no machine called nowhere"), "{why}");

    let why = refused_with(&add(&["by=two"]), 1);
    assert!(why.contains("`add` takes [by=int]"), "{why}");
    let why = refused_with(&here.zeno(&["pane", "call", &shell, "add"]), 1);
    assert!(why.contains("no method called add"), "{why}");

    let first = format!("{}.0", now.split_once('.').unwrap().0);
    let next = ["pane", "next-event", &row, "--after"];
    let told = ok(&here.zeno(&[&next[..], &[&first]].concat()));
    assert_eq!(told, format!("{now}  field  opens"));
    let told = ok(&here.zeno(&[&next[..], &["an-older-daemons.7"]].concat()));
    assert!(told.starts_with(&format!("{now}  missed")), "{told}");
    let why = refused_with(&here.zeno(&[&next[..], &[now, "--timeout", "10ms"]].concat()), 5);
    assert!(why.contains(&format!("--after {now}")), "{why}");
}

/// With no window, how long an agent has been in its state is the daemon's to say, as the moment
/// it saw the agent enter it: the same number a window gives, rather than none.
fn the_daemon_says_since_when(here: &Here, p2: &Value, text: &str) {
    let held = snapshot(&mut here.daemon.connect());
    let record = held.panes.iter().find(|record| record.pane == "p2").expect("the daemon holds p2");
    let since_ms = record.state_since_ms.expect("the daemon saw p2's agent go idle");
    assert_eq!(p2["state_since_ms"], json!(since_ms));

    let callsign = p2["callsign"].as_str().expect("p2 has a callsign");
    let row = pane_row(text, callsign);
    let held_for = |word: &str| {
        word.len() > 1
            && word.ends_with(['s', 'm', 'h', 'd'])
            && word[..word.len() - 1].chars().all(|c| c.is_ascii_digit())
    };
    assert!(
        row.split_whitespace().any(held_for),
        "p2's row says no time in its state, though its daemon knows it:\n{row}"
    );
}

fn pane_row<'a>(listing: &'a str, callsign: &str) -> &'a str {
    listing
        .lines()
        .find(|line| line.split_whitespace().next() == Some(callsign))
        .unwrap_or_else(|| panic!("{callsign} is not listed:\n{listing}"))
}

/// The callsign `pane`'s daemon drew it.
fn callsign_of(here: &Here, pane: &str) -> String {
    let held = snapshot(&mut here.daemon.connect());
    let record = held.panes.into_iter().find(|record| record.pane == pane);
    record.and_then(|record| record.callsign).unwrap_or_else(|| panic!("{pane} has no callsign"))
}

/// With no window, `--layout` draws each tab from the daemon's own tree, places each pane in it as
/// a window would, and asks the daemon for the sizes.
fn the_layout_is_the_daemons_trees(here: &Here) {
    let laid: Value =
        serde_json::from_str(&ok(&here.zeno(&["--json", "window", "--layout"]))).unwrap();
    let layout = &laid["tabs"][0]["layout"];
    assert_eq!(layout["axis"], json!("columns"), "p2 and p3 went to p1's right: {laid}");
    let mut widths = 0.0;
    for pane in laid["panes"].as_array().into_iter().flatten() {
        assert!(pane["cells"]["cols"].as_u64().is_some_and(|cols| cols > 0), "{pane}");
        assert_eq!(
            pane["frame"]["height"],
            json!(1.0),
            "side by side, each the full height: {pane}"
        );
        widths += pane["frame"]["width"].as_f64().unwrap_or_default();
    }
    assert!((widths - 1.0).abs() < 1e-4, "the three frames share the tab's width: {laid}");
    let drawn = ok(&here.zeno(&["window", "--layout"]));
    let p3 = callsign_of(here, "p3");
    assert!(drawn.contains('┬') && drawn.contains(&p3), "three panes side by side:\n{drawn}");
}

#[test]
fn a_windowless_float_keeps_its_tab_and_leaves_the_split_tree_alone() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    let listing = || -> Value {
        serde_json::from_str(&ok(&here.zeno(&["--json", "window", "--layout"]))).unwrap()
    };
    let original = listing()["tabs"][0]["layout"].clone();
    let float = ok(&here.zeno(&["pane", "new", "--floating", "--pane", "p1"]));
    ok(&here.zeno(&["pane", "float", &float, "--bounds", "0.25", "0.125", "0.5", "0.75"]));
    ok(&here.zeno(&["pane", "float", &float, "--minimize"]));
    let minimized = listing();
    let row = minimized["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["callsign"] == float)
        .unwrap();
    assert_eq!(row["tab"], "t1", "{minimized}");
    assert_eq!(row["layout"], "floating", "{minimized}");
    assert_eq!(row["floating"]["minimized"], true, "{minimized}");
    assert_eq!(row["floating"]["bounds"]["x_fraction"], 0.25, "{minimized}");
    assert_eq!(minimized["tabs"][0]["layout"], original, "{minimized}");
    ok(&here.zeno(&["pane", "float", &float, "--restore"]));
    ok(&here.zeno(&["pane", "hide", &float]));
    ok(&here.zeno(&["pane", "show", &float]));
    let shown = listing();
    assert!(
        shown["panes"].as_array().unwrap().iter().any(|pane| {
            pane["callsign"] == float && pane["tab"] == "t1" && pane["layout"] == "floating"
        }),
        "{shown}"
    );
    ok(&here.zeno(&["pane", "tile", &float]));
    let tiled = listing();
    assert!(
        tiled["panes"].as_array().unwrap().iter().any(|pane| {
            pane["callsign"] == float && pane["tab"] == "t1" && pane["layout"] == "tiled"
        }),
        "{tiled}"
    );
}

#[test]
fn windowless_floats_do_not_open_on_top_of_each_other() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    std::fs::write(here.daemon.root().join("notes.md"), "# Notes").unwrap();
    let notes = here.daemon.root().join("notes.md").to_string_lossy().into_owned();

    ok(&here.zeno(&["pane", "new", "--floating", "--pane", "p1"]));
    ok(&here.zeno(&["pane", "new", "--floating", "--pane", "p1"]));
    ok(&here.zeno(&["pane", "float", "p2"]));
    ok(&here.zeno(&["canvas", "open", &notes, "--floating", "--pane", "p1"]));

    let tab = snapshot(&mut control).tabs.into_iter().find(|tab| tab.tab == "t1").unwrap();
    let origins: Vec<_> = tab
        .floating
        .unwrap()
        .panes
        .iter()
        .filter_map(|float| float.bounds)
        .map(|bounds| (bounds.x_fraction, bounds.y_fraction))
        .collect();
    assert_eq!(origins.len(), 4);
    for pair in origins.windows(2) {
        assert!(pair[1].0 > pair[0].0 && pair[1].1 > pair[0].1, "{origins:?}");
    }
}

#[test]
fn window_reports_a_conversation_in_the_daemons_split_tree() {
    use proto::pane_request::{CreateConversation, Request};

    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let home = here.daemon.api().welcome().machine.as_ref().unwrap().source.clone().unwrap().daemon;
    expect(
        &mut control,
        pane(Request::CreateConversation(CreateConversation {
            pane: "review-pane".into(),
            placement: Some(beside("p1", proto::Side::Right)),
            conversation: Some(proto::ConversationTarget {
                daemon: home.clone(),
                group: "review".into(),
            }),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
    let json: Value =
        serde_json::from_str(&ok(&here.zeno(&["--json", "window", "--layout"]))).unwrap();
    let pane = json["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["pane"] == "review-pane")
        .expect("the conversation is in the window report");
    assert_eq!(pane["conversation"], json!({ "daemon": home, "group": "review" }));
    assert_eq!(pane["type"], "conversation");
    assert_eq!(pane["content"], "conversation");
    assert_eq!(pane["state"], "unknown");
    assert_eq!(pane["frame"]["width"], 0.5);
    let drawn = ok(&here.zeno(&["window", "--layout"]));
    assert!(drawn.contains("conversation") && drawn.contains("review"), "{drawn}");

    // A conversation has no agent state to change, so a wait on one would never end.
    let waited = here.zeno(&[
        "pane",
        "wait",
        "--pane",
        "review-pane",
        "--until",
        "idle",
        "--timeout",
        "5",
        "--no-window",
    ]);
    assert!(
        refused_with(&waited, 1).contains("is a conversation and has no terminal"),
        "{}",
        complained(&waited)
    );
}

/// A wait for a state the pane is already in ends at once; one for a state it reaches later ends
/// when it does, naming the pane; and `idle` is met by the `done` a finish leaves.
fn a_wait_ends_when_the_agent_gets_there(here: &Here) {
    assert_eq!(ok(&here.zeno(&["pane", "wait", "--pane", "p2", "--until", "idle"])), "p2  idle");

    let wait =
        here.spawned(&["pane", "wait", "--pane", "p2", "--until", "working", "--timeout", "60"]);
    here.daemon.set_agent_state("p2", proto::AgentState::Working);
    let waited = wait.wait_with_output().unwrap();
    assert_eq!(ok(&waited), "p2  working");

    let wait =
        here.spawned(&["pane", "wait", "--pane", "p2", "--until", "idle", "--timeout", "60"]);
    here.daemon.set_agent_state("p2", proto::AgentState::Idle);
    let waited = ok(&wait.wait_with_output().unwrap());
    assert!(
        waited == "p2  done" || waited == "p2  idle",
        "an agent that finished with nobody looking is done, which a wait for idle accepts: {waited}"
    );

    let ran = here.zeno(&["pane", "wait", "--pane", "p2", "--until", "blocked", "--timeout", "1"]);
    refused_with(&ran, 5);
}

/// A wait on context says at once that the pane has not said its context, ends when the agent
/// says it is that full, and prints how full beside the state.
fn a_wait_on_context_ends_when_the_agent_says_it(here: &Here) {
    let ran = here.zeno(&["pane", "wait", "--pane", "p2", "--context", "80", "--timeout", "1"]);
    let complaint = refused_with(&ran, 5);
    assert!(
        complaint.contains("p2's adapter is not reporting"),
        "a wait its harness may never meet has to say so before the timeout does, and an agent \
         that ended a turn without reporting is one whose adapter is missing:\n{complaint}"
    );
    assert!(complaint.contains("not at 80% context within 1s"), "{complaint}");
    let by_word = callsign_of(here, "p2");
    let ran = here.zeno(&["pane", "wait", "--pane", &by_word, "--context", "80", "--timeout", "1"]);
    let complaint = refused_with(&ran, 5);
    assert!(
        complaint.contains("p2's adapter is not reporting"),
        "the pane named by its word has the same advice as by its id:\n{complaint}"
    );

    let wait =
        here.spawned(&["pane", "wait", "--pane", "p2", "--context", "80", "--timeout", "60"]);
    let report = proto::pane_request::Report {
        pane: "p2".to_string(),
        context_used: Some(85.0),
        context_tokens_update: Some(
            proto::pane_request::report::ContextTokensUpdate::ContextTokens(425_000),
        ),
        ..Default::default()
    };
    expect(
        &mut here.daemon.connect(),
        pane(proto::pane_request::Request::Report(report)),
        proto::Outcome::Done,
    );
    // `done`: the wait before this one left a finish nobody has looked at.
    assert_eq!(ok(&wait.wait_with_output().unwrap()), "p2  done  85% context");
    let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
    let p2 = listed["panes"].as_array().unwrap().iter().find(|pane| pane["pane"] == json!("p2"));
    assert_eq!(p2.map(|p2| &p2["facts"]["context_tokens"]), Some(&json!(425_000)), "{listed}");
}

/// With no window, `pane unread` asks the daemon, which paints the idle agent `done` until it is
/// seen, and `pane seen` marks it so; a pane with no agent has nothing to mark.
fn a_pane_is_marked_unread_by_the_daemon(here: &Here) {
    ok(&here.zeno(&["pane", "unread", "p2"]));
    let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
    let p2 = listed["panes"].as_array().unwrap().iter().find(|pane| pane["pane"] == json!("p2"));
    assert_eq!(p2.map(|p2| &p2["state"]), Some(&json!("done")), "{listed}");
    let done_rest = p2.expect("pane p2")["rest"].clone();
    assert!(done_rest["number"].as_u64().is_some(), "{listed}");
    let refused = refused_with(&here.zeno(&["pane", "unread", "--pane", "p1"]), 1);
    assert!(refused.contains("runs no agent"), "{refused}");

    ok(&here.zeno(&["pane", "seen", "p2"]));
    let after: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
    let p2 = after["panes"].as_array().unwrap().iter().find(|pane| pane["pane"] == json!("p2"));
    assert_eq!(p2.map(|p2| &p2["state"]), Some(&json!("idle")), "{after}");
    assert_eq!(p2.map(|p2| &p2["rest"]), Some(&done_rest), "{after}");
}

/// With no window, `pane compact` asks the daemon, and a shell, which has no context, is refused.
fn a_compaction_is_asked_of_the_daemon(here: &Here) {
    ok(&here.zeno(&["pane", "compact", "--pane", "p3"]));
    let heard = here.daemon.root().join("home/fake-agent-heard");
    until_some("the agent in p3 to read the compaction", || {
        std::fs::read_to_string(&heard).ok()?.lines().any(|line| line == "/compact").then_some(())
    });
    let refused = refused_with(&here.zeno(&["pane", "compact", "--pane", "p1"]), 1);
    assert!(refused.contains("runs no agent"), "{refused}");
    a_compaction_queued_says_what_it_waits_for(here);
    a_compaction_taken_holds_a_wait_for_rest(here);
    a_panes_thresholds_are_set_and_read_at_the_daemon(here);
    a_panes_plugin_setting_is_checked_and_kept_at_the_daemon(here);
}

#[test]
fn a_bare_cancel_takes_back_matching_unnamed_work() {
    let here = panes();
    here.daemon.set_agent_state("p3", proto::AgentState::Working);
    let ask = |verb: &str, options: &[&str]| {
        let mut args = vec!["pane", verb, "--pane", "p3"];
        args.extend_from_slice(options);
        ok(&here.zeno(&args))
    };
    let pending = || {
        let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
        let pane = listed["panes"].as_array().unwrap().iter().find(|pane| pane["pane"] == "p3");
        pane.unwrap()["pending"].clone()
    };

    for (verb, other) in [("compact", "clear"), ("clear", "compact")] {
        ask(verb, &["--operation", verb]);
        ask(verb, &["--cancel"]);
        assert_eq!(pending(), json!(["compaction"]));

        ask(verb, &["--then", "carry on"]);
        ask(other, &["--cancel"]);
        assert_eq!(pending(), json!(["compaction"]));
        ask(verb, &["--cancel"]);
        assert_eq!(pending(), json!([]));
        assert_eq!(ask(verb, &["--cancel"]), "(no matching unnamed work was queued)");
    }
}

/// With no window, `plugin set` gives a pane a setting of its own at its daemon, which checks
/// it against the plugin first.
fn a_panes_plugin_setting_is_checked_and_kept_at_the_daemon(here: &Here) {
    ok(&here.zeno(&["plugin", "set", "--pane", "p3", "compaction.nudge_at", "60"]));
    let refused = refused_with(
        &here.zeno(&["plugin", "set", "--pane", "p3", "compaction.nudge_at", "soon"]),
        1,
    );
    assert!(refused.contains("nudge_at"), "{refused}");
    let refused =
        refused_with(&here.zeno(&["plugin", "set", "--pane", "p3", "compaction.later", "1"]), 1);
    assert!(refused.contains("is not a setting the `compaction` plugin declares"), "{refused}");
    ok(&here.zeno(&["plugin", "set", "--pane", "p3", "compaction.nudge_at", "--unset"]));
}

/// With no window, `pane compaction` sets a pane's own thresholds at the daemon and reads back
/// what applies, which `zeno window --json` carries too.
fn a_panes_thresholds_are_set_and_read_at_the_daemon(here: &Here) {
    let unset = ok(&here.zeno(&["pane", "compaction", "--pane", "p3"]));
    assert_eq!(unset, "compact: off, nothing sets it\nnudge: off, nothing sets it");

    ok(&here.zeno(&["pane", "compaction", "--pane", "p3", "--nudge-at", "55", "--no-compact"]));
    let set = ok(&here.zeno(&["pane", "compaction", "--pane", "p3"]));
    assert_eq!(
        set,
        "compact: off, set for this pane\nnudge at 55%, set for this pane\n\
         compact in tokens: off, set for this pane"
    );
    let read: Value =
        serde_json::from_str(&ok(&here.zeno(&["--json", "pane", "compaction", "--pane", "p3"])))
            .unwrap();
    assert_eq!(read["nudge_at"], json!({ "percent": 55, "source": "pane", "from": null }));
    let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
    let p3 = listed["panes"].as_array().unwrap().iter().find(|pane| pane["pane"] == json!("p3"));
    assert_eq!(p3.map(|p3| &p3["nudge_at"]), Some(&read["nudge_at"]), "{listed}");

    ok(&here.zeno(&["pane", "compaction", "--pane", "p3", "--clear"]));
    let cleared = ok(&here.zeno(&["pane", "compaction", "--pane", "p3"]));
    assert_eq!(cleared, unset);
    let refused = refused_with(&here.zeno(&["pane", "compaction", "--pane", "p9", "--clear"]), 1);
    assert!(refused.contains("holds no pane called p9"), "{refused}");
}

/// A compaction asked of an agent at work says what it waits for, and `zeno window` shows it
/// queued until it is typed; the prompt it was asked to carry on with is typed after it.
fn a_compaction_queued_says_what_it_waits_for(here: &Here) {
    here.daemon.set_agent_state("p3", proto::AgentState::Working);
    let asked = ok(&here
        .zeno(&["pane", "compact", "--pane", "p3", "--then", "carry on", "keep", "the", "notes"]));
    assert_eq!(asked, "queued, waiting for its turn to end");
    let listed = ok(&here.zeno(&["window"]));
    assert!(listed.contains("(compaction queued, waiting for its turn to end)"), "{listed}");
    let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
    let p3 = listed["panes"].as_array().unwrap().iter().find(|pane| pane["pane"] == json!("p3"));
    assert_eq!(p3.map(|p3| &p3["pending"]), Some(&json!(["compaction"])), "{listed}");
    let behind = here.zeno(&["pane", "compact", "--pane", "p3", "--unless-pending"]);
    let refused = refused_with(&behind, 1);
    assert!(refused.contains("guard pending"), "{refused}");
    let elsewhere = here.zeno(&["pane", "clear", "p3", "--expect-session", "s-none"]);
    let refused = refused_with(&elsewhere, 1);
    assert!(refused.contains("guard session"), "{refused}");
    let nothing =
        ok(&here.zeno(&["pane", "compact", "--pane", "p3", "--operation", "never", "--cancel"]));
    assert_eq!(nothing, "(nothing was queued under that operation)");

    // At rest with a compaction queued, the agent is about to work on it, so a wait for rest
    // ends only once the compaction and the prompt after it have been typed.
    let wait =
        here.spawned(&["pane", "wait", "--pane", "p3", "--until", "idle,done", "--timeout", "60"]);
    here.daemon.set_agent_state("p3", proto::AgentState::Idle);
    let heard = here.daemon.root().join("home/fake-agent-heard");
    let waited = ok(&wait.wait_with_output().unwrap());
    let read = std::fs::read_to_string(&heard).unwrap_or_default();
    assert!(read.lines().any(|line| line == "/compact keep the notes"), "{waited}: {read}");
    until_some("the agent in p3 to read the compaction and then its prompt", || {
        let heard = std::fs::read_to_string(&heard).ok()?;
        let lines: Vec<&str> = heard.lines().collect();
        let compacted = lines.iter().position(|line| *line == "/compact keep the notes")?;
        lines[compacted..].contains(&"carry on").then_some(())
    });
    until_some("p3 to have nothing queued", || {
        let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).ok()?;
        let p3 = listed["panes"].as_array()?.iter().find(|pane| pane["pane"] == json!("p3"))?;
        (p3["pending"] == json!([])).then_some(())
    });
}

/// A wait for rest does not end as a compaction with no prompt after it is taken: the queue
/// empties then, and an agent whose hooks said it was idle reads working from the same moment
/// until they say it has rested again.
fn a_compaction_taken_holds_a_wait_for_rest(here: &Here) {
    let hooks_report = |state: proto::AgentState| {
        let mut report = proto::pane_request::Report {
            pane: "p3".to_string(),
            harness: "claude".to_string(),
            ..Default::default()
        };
        report.set_state(state);
        expect(
            &mut here.daemon.connect(),
            pane(proto::pane_request::Request::Report(report)),
            proto::Outcome::Done,
        );
    };
    let p3 = || {
        let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).ok()?;
        listed["panes"].as_array()?.iter().find(|pane| pane["pane"] == json!("p3")).cloned()
    };
    hooks_report(proto::AgentState::Working);
    ok(&here.zeno(&["pane", "compact", "--pane", "p3", "hold", "on"]));
    let mut wait =
        here.spawned(&["pane", "wait", "--pane", "p3", "--until", "idle,done", "--timeout", "60"]);
    hooks_report(proto::AgentState::Idle);
    let heard = here.daemon.root().join("home/fake-agent-heard");
    until_some("the agent in p3 to take the compaction and read working", || {
        let read = std::fs::read_to_string(&heard).ok()?;
        let p3 = p3()?;
        (read.lines().any(|line| line == "/compact hold on")
            && p3["pending"] == json!([])
            && p3["state"] == json!("working"))
        .then_some(())
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    if let Some(status) = wait.try_wait().unwrap() {
        let output = wait.wait_with_output().unwrap();
        panic!(
            "the wait ended ({status}) as the compaction was taken: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    hooks_report(proto::AgentState::Idle);
    ok(&wait.wait_with_output().unwrap());
}

/// With no window, `pane restart` asks the daemon, which says what it typed to resume the session,
/// and a shell, which has no session, is refused.
fn an_agent_is_restarted_by_the_daemon(here: &Here) {
    let report = proto::pane_request::Report {
        pane: "p2".to_string(),
        harness: "claude".to_string(),
        session: Some("s-9".to_string()),
        ..Default::default()
    };
    expect(
        &mut here.daemon.connect(),
        pane(proto::pane_request::Request::Report(report)),
        proto::Outcome::Done,
    );
    let said = ok(&here.zeno(&["pane", "restart", "--pane", "p2", "--env", "FAKE=1"]));
    assert!(
        said.starts_with("p2  ended claude and typed: FAKE='1' ")
            && said.ends_with("'--resume' 's-9'"),
        "{said}"
    );
    here.daemon.until_agent("p2", proto::AgentState::Idle);
    let refused = refused_with(&here.zeno(&["pane", "restart", "--pane", "p1"]), 1);
    assert!(refused.contains("nothing to resume"), "{refused}");
    let refused = refused_with(&here.zeno(&["pane", "restart-type", "p1"]), 1);
    assert!(refused.contains("nothing to restart"), "{refused}");
}

/// A pane is hidden, made quiet and shown again with no window, by the daemon holding it, which
/// is what lets a machine keep a hidden pane while nothing is attached to it.
fn hiding_and_quiet_are_asked_of_the_daemon(here: &Here) {
    let mut control = here.daemon.connect();
    let tab_of = |control: &mut _, pane: &str| {
        let held = snapshot(control);
        held.tabs
            .into_iter()
            .find(|tab| tab_shape_holds(tab, pane))
            .unwrap_or_else(|| panic!("{pane} is in no tab"))
    };
    ok(&here.zeno(&["pane", "hide", "--pane", "p2"]));
    assert!(tab_of(&mut control, "p2").hidden, "p2's tab is not hidden");
    let listed = ok(&here.zeno(&["window"]));
    let hidden_from = listed.lines().position(|line| line == "hidden");
    let p2 = callsign_of(here, "p2");
    let p2_at = listed.lines().position(|line| line.split_whitespace().next() == Some(p2.as_str()));
    assert!(
        matches!((hidden_from, p2_at), (Some(heading), Some(row)) if row > heading),
        "p2 is not listed under `hidden`:\n{listed}"
    );

    ok(&here.zeno(&["pane", "quiet", "--pane", "p2"]));
    let quiet = |control: &mut _| {
        snapshot(control)
            .panes
            .into_iter()
            .find(|pane| pane.pane == "p2")
            .is_some_and(|pane| pane.quiet)
    };
    assert!(quiet(&mut control), "p2 is not quiet");
    assert!(
        ok(&here.zeno(&["window"]))
            .lines()
            .any(|line| line.contains(&p2) && line.contains("(quiet)"))
    );
    ok(&here.zeno(&["pane", "quiet", "--pane", "p2", "--off"]));
    assert!(!quiet(&mut control), "p2 is still quiet");

    ok(&here.zeno(&["pane", "show", "--pane", "p2"]));
    assert!(!tab_of(&mut control, "p2").hidden, "p2's tab is still hidden");
    // Showing a pane that is not hidden is already done, and says so as a success.
    ok(&here.zeno(&["pane", "show", "--pane", "p2"]));
}

/// A pane is made, named and closed with no window, by the daemon holding the panes, which is what
/// lets an agent on a devenv start and retire workers while the laptop holding its window is gone.
fn panes_are_made_renamed_and_closed_by_the_daemon(here: &Here) {
    let mut control = here.daemon.connect();
    // The pane is told the window the caller was, so it drives that window once one is back.
    let told = format!("test \"$ZENO_SOCKET\" = '{}' && echo window-told", here.window);
    let made = made_id(here, &["--pane", "p1", "--down", "--name", "worker", "--run", &told]);
    until_text(&mut control, &made, "window-told");
    let held = snapshot(&mut control);
    let record = held.panes.iter().find(|pane| pane.pane == made);
    let record = record.unwrap_or_else(|| panic!("the daemon holds no {made}: {held:?}"));
    assert_eq!(record.name.as_deref(), Some("worker"));
    let tab = held.tabs.iter().find(|tab| tab_shape_holds(tab, &made)).expect("made in a tab");
    assert!(
        tab.tab == "t1" && tab_shape_holds(tab, "p1") && !tab.hidden,
        "a split of p1 lands in p1's tab: {tab:?}"
    );

    let hidden = made_id(here, &["--pane", "p1", "--hidden"]);
    let held = snapshot(&mut control);
    let tab = held.tabs.iter().find(|tab| tab_shape_holds(tab, &hidden)).expect("made in a tab");
    assert!(tab.hidden && !tab_shape_holds(tab, "p1"), "a hidden tab of its own: {tab:?}");

    // Outside every pane, with no pane named, there is no keyboard's pane to split.
    let said: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "pane", "new"]))).unwrap();
    let alone = said["pane"].as_str().unwrap_or_else(|| panic!("a pane: {said}")).to_string();
    assert_eq!(
        said["callsign"],
        json!(callsign_of(here, &alone)),
        "said with its callsign: {said}"
    );
    let held = snapshot(&mut control);
    let tab = held.tabs.iter().find(|tab| tab_shape_holds(tab, &alone)).expect("made in a tab");
    assert!(tab.tab != "t1" && !tab.hidden, "a tab of its own, shown: {tab:?}");

    ok(&here.zeno(&["pane", "rename", "--pane", "worker", "  lead  "]));
    let label = |control: &mut _| {
        snapshot(control)
            .panes
            .into_iter()
            .find(|pane| pane.pane == made)
            .and_then(|pane| pane.name)
    };
    assert_eq!(label(&mut control).as_deref(), Some("lead"), "renamed, trimmed, by its name");
    // Its callsign still reaches it, renamed as it is.
    let callsign = callsign_of(here, &made);
    ok(&here.zeno(&["pane", "rename", "--pane", &callsign, "lead again"]));
    assert_eq!(label(&mut control).as_deref(), Some("lead again"), "renamed by its callsign");
    ok(&here.zeno(&["pane", "rename", "--pane", &made, ""]));
    assert_eq!(label(&mut control), None, "a blank name takes the name away");

    for pane in [&made, &hidden, &alone] {
        ok(&here.zeno(&["pane", "close", "--pane", pane]));
    }
    let left = snapshot(&mut control);
    assert!(
        !left.panes.iter().any(|pane| [&made, &hidden, &alone].contains(&&pane.pane)),
        "all three closed: {left:?}"
    );
    let refused = refused_with(&here.zeno(&["pane", "close", "--pane", "p9nobody"]), 1);
    assert!(refused.contains("no pane called p9nobody"), "{refused}");
    let refused = refused_with(&here.zeno(&["pane", "rename", "--pane", "p9nobody", "x"]), 1);
    assert!(refused.contains("no pane called p9nobody"), "{refused}");
}

#[test]
fn close_after_turn_leaves_a_working_agent_until_it_rests() {
    let here = panes();
    let mut control = here.daemon.connect();
    here.daemon.set_agent_state("p3", proto::AgentState::Working);
    ok(&here.zeno(&["pane", "close", "--pane", "p3", "--after-turn"]));
    let mut open = || snapshot(&mut control).panes.iter().any(|pane| pane.pane == "p3");
    assert!(open());
    let window = ok(&here.zeno(&["window"]));
    assert!(window.contains("(closes after this turn)"), "{window}");
    here.daemon.end_turn_unasked();
    zeno_harness::until("the finished agent's pane to close", || !open(), ());
}

/// A closed pane is listed and brought back with no window, by its callsign or as the one closed
/// most recently, under its id and callsign.
fn a_closed_pane_is_reopened_by_the_daemon(here: &Here) {
    let made = made_id(here, &["--pane", "p1", "--name", "reopened"]);
    let callsign = callsign_of(here, &made);
    ok(&here.zeno(&["pane", "close", "--pane", &made]));

    let listed = ok(&here.zeno(&["pane", "reopen", "--list"]));
    assert!(listed.starts_with(&format!("{callsign}  reopened  no agent")), "{listed}");
    let listed: Value =
        serde_json::from_str(&ok(&here.zeno(&["--json", "pane", "reopen", "--list"]))).unwrap();
    assert_eq!(listed["closed"][0]["pane"], json!(made), "{listed}");

    assert_eq!(ok(&here.zeno(&["pane", "reopen", "--pane", &callsign])).trim(), callsign);
    let back = snapshot(&mut here.daemon.connect());
    let record = back.panes.iter().find(|pane| pane.pane == made).expect("back under its id");
    assert_eq!(record.name.as_deref(), Some("reopened"));

    ok(&here.zeno(&["pane", "close", "--pane", &made]));
    let said: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "pane", "reopen"]))).unwrap();
    assert_eq!((&said["pane"], &said["callsign"]), (&json!(made), &json!(callsign)), "{said}");
    let refused = refused_with(&here.zeno(&["pane", "reopen", "--pane", "p9nobody"]), 1);
    assert!(refused.contains("p9nobody"), "{refused}");
    ok(&here.zeno(&["pane", "close", "--pane", &made]));
}

#[test]
fn default_reopen_prefers_a_parent_and_falls_back_to_an_only_helper() {
    let here = Here::new(Daemon::start_held());
    let mut control = here.daemon.connect();
    make(&mut control, create("keeper", in_new_tab("t0")));
    make(&mut control, create("parent", in_new_tab("t1")));
    for (pane, tab) in [("helper-a", "t2"), ("helper-b", "t3")] {
        make(&mut control, helper(pane, "parent", among_helpers(tab, "helpers")));
    }
    let reopen = |callsign: Option<&str>| {
        let mut args = vec!["--json", "pane", "reopen"];
        if let Some(callsign) = callsign {
            args.extend(["--pane", callsign]);
        }
        let said: Value = serde_json::from_str(&ok(&here.zeno(&args))).unwrap();
        said["pane"].as_str().unwrap().to_string()
    };

    close_with_idle_helpers(&here.daemon, "parent", true);
    let list = snapshot(&mut control).closed;
    assert_eq!(list.len(), 3, "{list:?}");
    assert!(list[0].closed_with_parent && list[1].closed_with_parent, "{list:?}");
    assert_eq!(list[2].pane, "parent", "{list:?}");
    let parent = &list[2].callsign;
    let listed = ok(&here.zeno(&["pane", "reopen", "--list"]));
    let marked: Vec<bool> =
        listed.lines().map(|row| row.contains(&format!("closed with {parent} "))).collect();
    assert_eq!(marked, [true, true, false], "only the helpers name their parent:\n{listed}");
    let listed: Value =
        serde_json::from_str(&ok(&here.zeno(&["--json", "pane", "reopen", "--list"]))).unwrap();
    assert_eq!(listed["closed"][0]["parent"], json!(parent), "{listed}");
    assert_eq!(listed["closed"][0]["closed_with_parent"], json!(true), "{listed}");
    assert_eq!(listed["closed"][2]["closed_with_parent"], json!(false), "{listed}");
    assert_eq!(reopen(Some(&list[0].callsign)), list[0].pane);
    assert_eq!(reopen(None), "parent");
    until_some("the parent to bring back its remaining closed helper", || {
        snapshot(&mut control).closed.is_empty().then_some(())
    });

    close_with_idle_helpers(&here.daemon, "parent", false);
    let list = snapshot(&mut control).closed;
    assert_eq!(list.len(), 2, "{list:?}");
    assert!(list.iter().all(|pane| pane.closed_with_parent), "{list:?}");
    assert_eq!(reopen(Some(&list[0].callsign)), list[0].pane);
    assert_eq!(reopen(None), list[1].pane);
    let refusal = refused_with(&here.zeno(&["pane", "reopen"]), 1);
    assert!(refusal.contains("no pane closed"), "{refusal}");
}

/// A helper whose parent has closed names it by its callsign, as it did while the parent was open:
/// from the closed panes while the parent can be reopened, and then from what the helper itself
/// recorded.
#[test]
fn a_helper_names_its_closed_parent_by_its_callsign() {
    for remembered in [true, false] {
        let here = Here::new(Daemon::start_held());
        let mut control = here.daemon.connect();
        make(&mut control, create("keeper", in_new_tab("t0")));
        make(&mut control, create("parent", in_new_tab("t1")));
        make(&mut control, helper("helper", "parent", among_helpers("t2", "helpers")));
        let parent = callsign_of(&here, "parent");
        if !remembered {
            let forget = proto::SetReopenClosed { minutes: 0 };
            let forget = session(session_request::Request::SetReopenClosed(forget));
            expect(&mut control, forget, proto::Outcome::Done);
        }

        ok(&here.zeno(&["pane", "close", "--pane", "parent"]));

        let window = ok(&here.zeno(&["window"]));
        assert!(window.contains(&format!("(helper of {parent})")), "{remembered}:\n{window}");
    }
}

/// A pane's helpers are made with no window as with one: hidden, in one tab named for their parent,
/// listed as its own, and shown and hidden together.
fn helpers_are_made_by_the_daemon(here: &Here) {
    let mut control = here.daemon.connect();
    let first = made_id(here, &["--helper-of", "p1"]);
    let second = made_id(here, &["--helper-of", "p1", "--notify"]);
    let held = snapshot(&mut control);
    let parent = held.panes.iter().find(|pane| pane.pane == "p1").expect("p1 is held");
    let tab = held.tabs.iter().find(|tab| tab_shape_holds(tab, &first)).expect("made in a tab");
    assert!(tab.hidden && tab_shape_holds(tab, &second), "one hidden tab for both: {tab:?}");
    let label = tab.label.as_ref().and_then(|label| label.text.clone());
    assert_eq!(label, Some(format!("{}'s helpers", parent.name_or_callsign().unwrap())), "{tab:?}");
    for (helper, quiet) in [(&first, true), (&second, false)] {
        let record = held.panes.iter().find(|pane| &pane.pane == helper).expect("held");
        assert_eq!(record.parent.as_deref(), Some("p1"), "{record:?}");
        assert_eq!(record.quiet, quiet, "quiet unless --notify: {record:?}");
    }

    let window: Value = serde_json::from_str(&ok(&here.zeno(&["window", "--json"]))).unwrap();
    let parents: Vec<&Value> = window["hidden"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|tab| tab["panes"].as_array().into_iter().flatten())
        .filter(|pane| pane["pane"] == json!(first) || pane["pane"] == json!(second))
        .map(|pane| &pane["parent"])
        .collect();
    assert_eq!(parents, [&json!("p1"), &json!("p1")], "{window}");
    // Read as a person reads it, each is listed under its parent by its word, as a window lists it.
    let readable = ok(&here.zeno(&["window"]));
    for helper in [&first, &second] {
        let record = held.panes.iter().find(|pane| &pane.pane == helper).expect("held");
        let word = record.callsign.as_deref().expect("a helper has a word");
        let row = readable.lines().find(|row| row.trim_start().starts_with(&format!("{word} ")));
        assert!(row.is_some_and(|row| row.starts_with("         ")), "{word}:\n{readable}");
    }

    // Shown together and hidden again, the tab whole.
    let helpers_tab = |control: &mut _| {
        snapshot(control).tabs.into_iter().find(|tab| tab_shape_holds(tab, &first)).expect("held")
    };
    ok(&here.zeno(&["pane", "show", "--helpers-of", "p1"]));
    let shown = helpers_tab(&mut control);
    assert!(!shown.hidden && tab_shape_holds(&shown, &second), "{shown:?}");
    ok(&here.zeno(&["pane", "hide", "--helpers-of", "p1"]));
    assert!(helpers_tab(&mut control).hidden);
    // Showing one helper shows the tab they share, with the other still in it.
    ok(&here.zeno(&["pane", "show", "--pane", &first]));
    let shown = helpers_tab(&mut control);
    assert!(!shown.hidden && tab_shape_holds(&shown, &second), "{shown:?}");
    ok(&here.zeno(&["pane", "hide", "--helpers-of", "p1"]));
    let refused = refused_with(&here.zeno(&["pane", "show", "--helpers-of", "p2"]), 1);
    assert!(refused.contains("no helper of p2"), "{refused}");

    let refused = refused_with(&here.zeno(&["pane", "new", "--helper-of", "p9nobody"]), 1);
    assert!(refused.contains("no pane called p9nobody"), "{refused}");

    // Handed to another pane together, they move into a hidden tab named for it.
    let called = |pane: &str| {
        let record = held.panes.iter().find(|held| held.pane == pane).expect("held");
        record.name_or_callsign().expect("called something").to_string()
    };
    let handed = ok(&here.zeno(&["pane", "adopt", "--helpers-of", "p1", "--parent", "p2"]));
    for helper in [&first, &second] {
        let said = format!("{} is now a helper of {}", called(helper), called("p2"));
        assert!(handed.contains(&said), "{said}:\n{handed}");
    }
    let adopted = snapshot(&mut control);
    for helper in [&first, &second] {
        let record = adopted.panes.iter().find(|pane| &pane.pane == helper).expect("held");
        assert_eq!(record.parent.as_deref(), Some("p2"), "{record:?}");
    }
    let tab = helpers_tab(&mut control);
    let label = tab.label.as_ref().and_then(|label| label.text.clone());
    assert!(tab.hidden && tab_shape_holds(&tab, &second), "{tab:?}");
    assert_eq!(label, Some(format!("{}'s helpers", called("p2"))), "{tab:?}");
    let again = ok(&here.zeno(&["pane", "adopt", "--pane", &first, "--parent", "p2"]));
    assert!(again.contains("was a helper of"), "{again}");
    let refused = refused_with(&here.zeno(&["pane", "adopt", "p1", "--parent", "p2"]), 1);
    assert!(refused.contains("no helper"), "{refused}");
    let refused = refused_with(&here.zeno(&["pane", "adopt", &first, "--parent", &first]), 1);
    assert!(refused.contains("its own helper"), "{refused}");
    // With no window, nothing can say a parent this daemon does not hold is open anywhere.
    let refused = refused_with(&here.zeno(&["pane", "adopt", &first, "--parent", "p9nobody"]), 1);
    assert!(refused.contains("no pane called p9nobody"), "{refused}");
    // A helper taking over its parent's work takes the others, and not itself.
    let handed = ok(&here.zeno(&["pane", "adopt", "--helpers-of", "p2", "--parent", &first]));
    assert_eq!(handed.trim(), format!("{} is now a helper of {}", called(&second), called(&first)));
    let record = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == first);
    assert_eq!(record.and_then(|record| record.parent).as_deref(), Some("p2"));
    // The helper first, so closing its parent does not take it along.
    for pane in [&second, &first] {
        ok(&here.zeno(&["pane", "close", "--pane", pane]));
    }
}

fn tab_shape_holds(tab: &proto::Tab, pane: &str) -> bool {
    fn holds(node: &proto::Node, pane: &str) -> bool {
        match node.node.as_ref() {
            Some(proto::node::Node::Pane(held)) => held == pane,
            Some(proto::node::Node::Split(split)) => {
                split.first.as_ref().is_some_and(|first| holds(first, pane))
                    || split.second.as_ref().is_some_and(|second| holds(second, pane))
            }
            Some(proto::node::Node::Foreign(_)) | None => false,
        }
    }
    tab.root.as_ref().is_some_and(|root| holds(root, pane))
}

/// `window --watch --json` says each pane as it stands, then each change.
fn a_watch_prints_each_change(here: &Here) {
    let mut watch = here.spawned(&["--json", "window", "--watch"]);
    let lines = lines_of(&mut watch);
    let mut first = Vec::new();
    for _ in 0..3 {
        first.push(next_json(&lines, "a pane as it stands")["pane"].clone());
    }
    first.sort_by_key(ToString::to_string);
    assert_eq!(first, [json!("p1"), json!("p2"), json!("p3")]);

    here.daemon.set_agent_state("p3", proto::AgentState::Working);
    let changed = next_json(&lines, "p3 starting work");
    assert_eq!(
        (&changed["pane"], &changed["state"]),
        (&json!("p3"), &json!("working")),
        "{changed}"
    );
    let _ = watch.kill();
    let _ = watch.wait();
}

/// A wait on a pane that closes can never end, so it fails naming the pane.
fn a_wait_on_a_pane_that_closes_is_refused(here: &Here) {
    // The wait has to be following the daemon before the close, or it is refused as a pane
    // nobody holds: so the close waits for the daemon to log one more subscription.
    let subscribed = r#""request":"session.subscribe""#;
    let mut logging = here.daemon.connect();
    let follow = session_request::Request::FollowLog(session_request::FollowLog { after: None });
    let replayed = match expect(&mut logging, session(follow), proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::Followed(followed)) => followed.newest,
        other => panic!("a follow answered with {other:?}"),
    };
    let before = logging
        .logged_through(replayed, PATIENCE)
        .iter()
        .filter(|line| line.line.contains(subscribed))
        .count();
    let wait =
        here.spawned(&["pane", "wait", "--pane", "p3", "--until", "blocked", "--timeout", "60"]);
    logging.logged_times_until(subscribed, before + 1, PATIENCE);
    let mut control = here.daemon.connect();
    expect(&mut control, close_request("p3"), proto::Outcome::Done);
    let ended = wait.wait_with_output().unwrap();
    let refused = refused_with(&ended, 1);
    assert!(refused.contains("pane p3 closed before it was blocked"), "{refused}");
}

/// An agent whose program stops reading gets nowhere until it reads again, so a wait for it to
/// ask for somebody ends refused, naming why; `zeno window` says it is stuck and what it left; and a wait
/// for `stuck` is answered.
fn a_wait_on_an_agent_that_stops_reading_is_refused(here: &Here) {
    ok(&here.zeno(&["pane", "send", "--pane", "p2", "--enter", "deaf 600"]));
    until_deaf(&here.daemon, "p2");
    let wait =
        here.spawned(&["pane", "wait", "--pane", "p2", "--until", "blocked", "--timeout", "60"]);
    ok(&here.zeno(&["pane", "send", "--pane", "p2", "--enter", "are you there"]));
    let ended = wait.wait_with_output().unwrap();
    let refused = refused_with(&ended, 1);
    assert!(
        refused.contains("pane p2 is stuck") && refused.contains("stopped reading its input"),
        "{refused}"
    );
    assert_eq!(ok(&here.zeno(&["pane", "wait", "--pane", "p2", "--until", "stuck"])), "p2  stuck");
    let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
    let p2 = listed["panes"].as_array().unwrap().iter().find(|pane| pane["pane"] == json!("p2"));
    let p2 = p2.unwrap_or_else(|| panic!("p2 is listed: {listed}"));
    assert_eq!(p2["state"], json!("stuck"), "{listed}");
    assert_eq!(p2["unread_input"]["bytes"], json!(14), "the line sent, and its Return: {listed}");
}

/// A line over 1024 bytes into `cat`, which reads in canonical mode, is never delivered, and a
/// confirmed send says so with the window's own words rather than exiting 0.
fn a_send_the_pane_never_shows_is_refused(here: &Here) {
    ok(&here.zeno(&["pane", "send", "--pane", "p1", "--enter", "cat"]));
    let mut control = here.daemon.connect();
    until_text(&mut control, "p1", "cat\n");
    let long = format!("{}end", "x".repeat(1100));
    let ran =
        here.zeno(&["pane", "send", "--pane", "p1", "--enter", "--confirm", "--force", &long]);
    let refused = refused_with(&ran, 1);
    assert!(
        refused.contains("only its start shows") && refused.contains("canonical mode"),
        "{refused}"
    );

    // The terminal holds what fit of that line and drops every byte after it, a Return included,
    // so `cat` never gets a line and nothing sent to p1 shows until Ctrl-C clears it.
    let ran = here.zeno(&["pane", "send", "--pane", "p1", "--enter", "--confirm", "echo held"]);
    refused_with(&ran, 1);
    ok(&here.zeno(&["pane", "send", "--pane", "p1", "--key", "ctrl+c"]));
    until_some("the shell prompt to return after Ctrl-C", || {
        let text = read_text(&mut control, "p1", 0, 0).text;
        (text.trim_end().lines().last() == Some("$")).then_some(())
    });
    ok(&here.zeno(&["pane", "send", "--pane", "p1", "--enter", "--confirm", "echo cleared"]));
    until_text(&mut control, "p1", "cleared\n");
}

#[test]
fn a_send_checks_canonical_line_lengths_before_queueing() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    let start_reader = |control: &mut zeno_harness::Control, name: &str, modes: &str| {
        let out = here.daemon.root().join(name);
        make(
            control,
            proto::pane_request::Create {
                command: Some(format!(
                    "{}; printf 'receiving\\n'; exec cat > '{}'",
                    zeno_harness::stty(modes),
                    out.display()
                )),
                ..create(name, in_new_tab(&format!("t-{name}")))
            },
        );
        until_text(control, name, "receiving");
        out
    };
    let canonical = start_reader(&mut control, "canonical", "icanon icrnl -inlcr -igncr -echo");
    let raw = start_reader(&mut control, "raw", "raw -echo");
    let send = |pane: &str, text: &str| here.zeno(&["pane", "send", pane, "--enter", text]);
    let line_bytes = if cfg!(target_os = "macos") { 1023 } else { 4095 };
    let boundary = "x".repeat(line_bytes);
    let too_long = format!("é{boundary}");
    let refused = refused_with(&send("canonical", &format!("keep out\n{too_long}")), 1);
    assert!(refused.contains("canonical mode") && refused.contains("--force"), "{refused}");

    let text = format!("{boundary}\nsecond line");
    let complete = format!("{text}\n");
    ok(&send("canonical", &text));
    until_some(
        "the canonical program to read both lines and nothing from the refused send",
        || (std::fs::read_to_string(&canonical).ok()? == complete).then_some(()),
    );

    ok(&send("raw", &too_long));
    until_some("the raw program to read the entire oversized line", || {
        (std::fs::read_to_string(&raw).ok()? == format!("{too_long}\r")).then_some(())
    });
    ok(&here.zeno(&["pane", "send", "canonical", "--force", "--enter", &too_long]));
}

/// Text sent into an agent's prompt that already holds a draft is refused, naming the draft,
/// since the next Return would submit both as one prompt. `--append` adds to it, and Return
/// alone, or a lone space with it, still submits what the prompt holds.
fn a_send_into_a_prompt_holding_a_draft_is_refused(here: &Here) {
    ok(&here.zeno(&["pane", "send", "--pane", "p3", "half typed"]));
    let mut control = here.daemon.connect();
    until_text(&mut control, "p3", "PROBE-PROMPT> half typed");
    let refused = until_some("a send into the draft to be refused", || {
        let ran = here.zeno(&["pane", "send", "--pane", "p3", "--enter", "/clear"]);
        (ran.status.code() == Some(1)).then(|| complained(&ran))
    });
    assert!(refused.contains("already holds \"half typed\""), "{refused}");
    assert!(refused.contains("--append"), "{refused}");

    ok(&here.zeno(&["pane", "send", "--pane", "p3", "--append", " and more"]));
    until_text(&mut control, "p3", "PROBE-PROMPT> half typed and more");
    ok(&here.zeno(&["pane", "send", "--pane", "p3", " ", "--enter"]));
    let heard = here.daemon.root().join("home/fake-agent-heard");
    until_some("the agent in p3 to read the draft it was sent with", || {
        let heard = std::fs::read_to_string(&heard).ok()?;
        heard.lines().any(|line| line == "half typed and more ").then_some(())
    });
    let heard = std::fs::read_to_string(&heard).unwrap();
    assert!(!heard.contains("/clear"), "the refused send was typed: {heard}");
}

/// The agent in p2 takes `working` and repaints, so nothing of what it took shows, which exits 4
/// as the window's answer does: it may have been taken, so sending it again is not safe.
///
/// With its echo off, so the line never shows at all. Echoed, it shows until the agent reads it
/// and repaints, and a confirmation that looks first sees it arrive, which is a right answer to a
/// different case. Blocked first, so the agent has turned its echo off by the time anything else
/// is typed.
fn a_line_the_agent_took_and_repainted_is_unanswered(here: &Here) {
    here.daemon.type_into("p2", "unechoed");
    here.daemon.set_agent_state("p2", proto::AgentState::Blocked);
    let ran = here.zeno(&["pane", "send", "--pane", "p2", "--enter", "--confirm", "working"]);
    let unknown = refused_with(&ran, 4);
    assert!(unknown.contains("cannot be told from the screen"), "{unknown}");
    here.daemon.until_agent("p2", proto::AgentState::Working);
    here.daemon.type_into("p2", "echoed");
    here.daemon.set_agent_state("p2", proto::AgentState::Idle);
}

#[test]
fn a_confirmed_return_does_not_count_a_slash_menu_as_submission() {
    // Captured from Claude Code 2.1.351 in an 80-column Zeno pane, with the scratch directory
    // shortened and blank rows removed. Return is ignored by this fixture while the menu opens.
    let before = include_str!("../../../../corpus/claude-code-2.1.351/slash-menu-before.txt");
    let after = include_str!("../../../../corpus/claude-code-2.1.351/slash-menu-after.txt");
    let here = Here::new(Daemon::start_built());
    let root = here.daemon.root();
    let (idle, menu, launcher) = (root.join("idle"), root.join("menu"), root.join("claude"));
    std::fs::write(&idle, before).unwrap();
    std::fs::write(&menu, after).unwrap();
    zeno_harness::write_local_script(
        &launcher,
        &format!(
            "stty -echo icrnl; cat '{}'; IFS= read -r line; \
             printf '\\033[2J\\033[H'; cat '{}'; IFS= read -r line",
            idle.display(),
            menu.display()
        ),
    );
    let mut control = here.daemon.connect();
    make(
        &mut control,
        proto::pane_request::Create {
            command: Some(format!("exec '{}'", launcher.display())),
            grid: Some(proto::Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 }),
            ..create("p1", in_new_tab("t1"))
        },
    );
    here.daemon.until_agent("p1", proto::AgentState::Idle);

    let sent = here.zeno(&["pane", "send", "--pane", "p1", "/clear", "--enter", "--confirm"]);
    let complaint = refused_with(&sent, 4);
    assert!(complaint.contains("still holds a draft"), "{complaint}");
    let text = read_text(&mut control, "p1", 0, 0).text;
    assert!(text.contains("❯\u{a0}/clear") && text.contains("Start a new session"), "{text}");
}

/// Keys go to the daemon as the window sends them, and a Return pressed alone is a send of its
/// own. A key nobody knows is refused before anything is sent.
///
/// At p1's shell, which keeps the line it ran on screen. The agent in p2 repaints over a line
/// the moment it reads it, so the text would show only for the 50ms before the Return, and a
/// confirmation that reads after that cannot tell whether it was taken.
fn keys_are_pressed_without_a_window(here: &Here) {
    ok(&here.zeno(&["pane", "send", "--pane", "p1", "--key", "enter", "--confirm", "echo keyed"]));
    let mut control = here.daemon.connect();
    // The output's own row, which only the Return running the command prints.
    until_text(&mut control, "p1", "\nkeyed\n");
    ok(&here.zeno(&["pane", "send", "--pane", "p1", "--enter", "--confirm"]));
    let refused = refused_with(&here.zeno(&["pane", "send", "--pane", "p1", "--key", "hyper"]), 1);
    assert!(refused.contains("nothing was sent"), "{refused}");
}

fn delayed_menu() -> Here {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    // Switch cursor modes at each redraw so a key sent during the redraw carries the old mode.
    let menu = r#"
        normal=$(printf '\033[B')
        application=$(printf '\033OB')
        expected=$normal
        printf '\033[?1lselected option 1'
        for selection in 2 3 4; do
            key=$(dd bs=1 count=3 2>/dev/null)
            if [ "$key" != "$expected" ]; then
                printf '\r\033[2Kkey sent before redraw'
                break
            fi
            sleep 0.10
            if [ "$expected" = "$normal" ]; then
                expected=$application
                mode=h
            else
                expected=$normal
                mode=l
            fi
            printf '\033[?1%s\r\033[2Kselected option %s' "$mode" "$selection"
        done
        cat >/dev/null
    "#;
    let command = format!("{}; {menu}", zeno_harness::stty("raw -echo"));
    make(
        &mut control,
        proto::pane_request::Create { command: Some(command), ..create("p1", in_new_tab("t1")) },
    );
    until_text(&mut control, "p1", "selected option 1");
    here
}

#[test]
fn a_read_right_after_a_key_shows_the_moved_selection() {
    let here = delayed_menu();
    ok(&here.zeno(&["pane", "send", "--pane", "p1", "--key", "down"]));
    let screen = ok(&here.zeno(&["pane", "read", "--pane", "p1"]));
    assert!(screen.contains("selected option 2"), "{screen}");
}

#[test]
fn three_separate_down_commands_follow_each_redraw() {
    let here = delayed_menu();
    for _ in 0..3 {
        ok(&here.zeno(&["pane", "send", "--pane", "p1", "--key", "down"]));
    }
    let screen = ok(&here.zeno(&["pane", "read", "--pane", "p1"]));
    assert!(screen.contains("selected option 4"), "{screen}");
}

#[test]
fn only_a_missing_window_is_answered_by_the_daemon() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));

    let refused = refused_with(&here.zeno(&["tab", "focus", "--next"]), 3);
    assert!(
        refused.contains("pane verbs") && refused.contains("still work"),
        "a verb only a window can carry out says what works without one:\n{refused}"
    );
    // Which machine a window calls `elsewhere` is the window's to know.
    let refused = refused_with(&here.zeno(&["pane", "new", "--daemon", "elsewhere"]), 3);
    assert!(refused.contains("still work"), "{refused}");

    let named = here.zeno(&["--socket", &here.window, "pane", "read", "--pane", "p1"]);
    let refused = refused_with(&named, 3);
    assert!(
        refused.contains("--socket said"),
        "a window the caller named is not passed over for the daemon:\n{refused}"
    );

    let refused = refused_with(&here.zeno(&["--no-window", "tab", "new"]), 1);
    assert!(refused.contains("no workstation link"), "{refused}");
}

#[test]
fn tab_reorder_and_pane_move_use_the_workstation_with_no_app() {
    use proto::workspace_request::{self as asking, Ask};
    use proto::workspace_snapshot as wire;

    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::SetMachineLinks(proto::SetMachineLinks::default())),
        proto::Outcome::Done,
    );
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    make(&mut control, create("p3", beside("p2", proto::Side::Right)));
    let tab = |id: &str, pane: &str| wire::Tab {
        id: id.into(),
        regions: vec![wire::Region {
            daemon: "local".into(),
            pane: Some(pane.into()),
            keyboard: true,
            ..Default::default()
        }],
    };
    let window = wire::Window {
        window_id: "window-1".into(),
        tabs: vec![tab("t1", "p1"), tab("t2", "p2")],
        active_tab: Some("t1".into()),
        open: true,
        presentation: Some(wire::Presentation::default()),
        ..Default::default()
    };
    let request = |ask| {
        session(session_request::Request::Workspace(proto::WorkspaceRequest {
            ask: Some(ask),
            ..Default::default()
        }))
    };
    expect(
        &mut control,
        request(Ask::PutWindow(asking::PutWindow { window: Some(window) })),
        proto::Outcome::Done,
    );
    ok(&here.zeno(&["tab", "reorder", "t2", "--before", "t1"]));
    ok(&here.zeno(&["tab", "move", "--tab", "t2", "--after", "t1"]));
    ok(&here.zeno(&["tab", "move", "--tab", "t2", "--before", "t1"]));
    ok(&here.zeno(&["pane", "move", "p3", "--tab", "t1"]));
    let held = snapshot(&mut control);
    assert!(held.panes.iter().any(|pane| pane.pane == "p3"));
    let tab = held.tabs.iter().find(|tab| tab.tab == "t1").unwrap();
    let root = zeno_daemon_client::convert::tab(tab.clone()).unwrap().root.unwrap();
    assert!(root.panes().iter().any(|pane| pane.as_str() == "p3"));
    let Some(proto::answer::Detail::Workspace(workspace)) =
        expect(&mut control, request(Ask::Get(asking::Get {})), proto::Outcome::Done).answer.detail
    else {
        panic!("missing workspace")
    };
    assert_eq!(workspace.windows[0].tabs[0].id, "t2");
    assert_eq!(workspace.windows[0].active_tab.as_deref(), Some("t1"));
}

/// `zeno daemons` is about the machine, so it answers with no window: the records this machine
/// wrote are read and each socket dialed from the CLI itself. A record whose daemon is not there
/// still reads `gone`, and what a window would add - which daemon it uses - is not claimed.
#[test]
fn the_daemons_on_this_machine_are_listed_with_no_window() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let records = here.home.join("state").join("daemons").display().to_string();
    let socket = here.daemon.socket_path().display().to_string();
    zeno_daemon_client::records::started(&records, &socket);
    let ended = here.daemon.root().join("ended.sock").display().to_string();
    zeno_daemon_client::records::started(&records, &ended);

    let text = ok(&here.zeno(&["daemons"]));
    assert!(text.starts_with("No window answered"), "{text}");
    assert!(
        text.contains("1 pane") && !text.contains("pane(s)") && text.contains(&socket),
        "{text}"
    );
    assert!(text.contains("gone ·") && text.contains(&ended), "{text}");
    assert!(!text.contains("this window"), "{text}");

    let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "daemons"]))).unwrap();
    assert_eq!(listed["answered_without_window"], json!(true), "{listed}");
    let row = |socket: &str| {
        listed["daemons"].as_array().unwrap().iter().find(|row| row["socket"] == json!(socket))
    };
    let live = row(&socket).expect("the live daemon is listed");
    assert_eq!((&live["state"], &live["panes"]), (&json!("answering"), &json!(1)), "{listed}");
    assert!(live["attached_here"].is_null(), "{listed}");
    assert_eq!(row(&ended).expect("the ended daemon is listed")["state"], json!("gone"));
}

/// A daemon whose app is gone answers as ever while macOS refuses its panes files, so its row is
/// where somebody looking for a broken drive can learn it is not the drive.
#[cfg(target_os = "macos")]
#[test]
fn a_daemon_whose_app_is_gone_says_what_macos_may_refuse() {
    let app = std::env::temp_dir().join(format!("zeno-cli-{}-Gone.app", std::process::id()));
    let binary = zeno_harness::daemon_in_app(zeno_harness::built_daemon(), &app);
    let here = Here::new(Daemon::start_as_own_app(binary, &[]));
    let records = here.home.join("state").join("daemons").display().to_string();
    let socket = here.daemon.socket_path().display().to_string();
    zeno_daemon_client::records::started(&records, &socket);
    let refused = "macOS may refuse its panes external drives";

    let text = ok(&here.zeno(&["daemons"]));
    assert!(text.contains(&socket) && !text.contains(refused), "{text}");

    std::fs::remove_dir_all(&app).unwrap();
    let text = ok(&here.zeno(&["daemons"]));
    assert!(text.contains(refused) && text.contains("-Gone.app, which started it"), "{text}");
}

/// A daemon that answers its handshake and then does not say what it holds is listed with its
/// count unknown, in both outputs, and not as one that holds nothing.
#[test]
fn a_daemon_that_does_not_say_what_it_holds_is_listed_as_unknown() {
    let here = Here::new(Daemon::start_built());
    let relay = here.daemon.withholding_answers_where(|request| {
        matches!(
            &request.service,
            Some(proto::request::Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::Snapshot(_)),
            }))
        )
    });
    let records = here.home.join("state").join("daemons").display().to_string();
    let socket = relay.socket_path().display().to_string();
    zeno_daemon_client::records::started(&records, &socket);

    let text = ok(&here.zeno(&["daemons"]));
    assert!(text.contains("holds an unknown number of panes"), "{text}");
    assert!(!text.contains("holding nothing"), "{text}");

    let listed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "daemons"]))).unwrap();
    let live = &listed["daemons"][0];
    assert_eq!(live["state"], json!("answering"), "{listed}");
    assert!(live["panes"].is_null(), "an unknown count must not read as zero: {listed}");
    assert!(live["holdings_unknown"].is_string(), "{listed}");
}

/// A window that takes the connection and never answers does not stop `zeno daemons`, which is
/// when it is most wanted: it says which daemons are alive before anyone decides what to restart.
#[test]
fn the_daemons_are_listed_while_the_window_never_answers() {
    let here = Here::new(Daemon::start_built());
    let listener = std::os::unix::net::UnixListener::bind(&here.window).unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            held.push(stream);
        }
    });
    let records = here.home.join("state").join("daemons").display().to_string();
    zeno_daemon_client::records::started(
        &records,
        &here.daemon.socket_path().display().to_string(),
    );

    let started = std::time::Instant::now();
    let asked = here.zeno(&["daemons"]);
    let text = ok(&asked);

    assert!(started.elapsed() < std::time::Duration::from_secs(20), "{:?}", started.elapsed());
    assert!(text.contains("answering"), "{text}");
    assert!(complained(&asked).contains("zeno-daemon answered instead"), "{}", complained(&asked));
}

/// Listens on `here`'s window socket and never answers, as a devenv's forward of a laptop that has
/// gone to sleep does.
fn never_answering(here: &Here) {
    let listener = std::os::unix::net::UnixListener::bind(&here.window).unwrap();
    std::thread::spawn(move || {
        // Held, not read: each connection stays open and nothing ever comes back.
        let mut held = Vec::new();
        for stream in listener.incoming() {
            held.push(stream);
        }
    });
}

/// In `--json`, the daemon's answer in place of a silent window says so inside the one document
/// it prints, and nothing on stderr: an agent reads the two streams merged, and a second document
/// there breaks a parser expecting one (kan a_2wrqmkhfA).
#[test]
fn a_json_answer_for_a_silent_window_is_one_document_holding_the_note() {
    let here = Here::new(Daemon::start_built());
    never_answering(&here);
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");

    for asked in [&["window", "--json"][..], &["pane", "read", "--pane", "p1", "--json"]] {
        let answered = here.zeno(asked);
        assert_eq!(answered.status.code(), Some(0), "{asked:?}: {}", complained(&answered));
        let merged = format!("{}{}", said(&answered), complained(&answered));
        let document: Value = serde_json::from_str(&merged).unwrap_or_else(|error| {
            panic!("{asked:?} printed more than one document ({error}):\n{merged}")
        });
        let note = document["note"].as_str().unwrap_or_default();
        assert!(
            note.contains(&here.window) && note.contains("zeno-daemon answered instead"),
            "{asked:?}: {document}"
        );
        assert_eq!(complained(&answered), "", "{asked:?} wrote to stderr");
    }
}

/// A window that takes the connection and never answers - a devenv's forward of a laptop that has
/// gone to sleep - is passed over for the daemon as a missing one is, and the answer says so
/// (kan a_2ZNnSyiXR). A verb only a window carries out is refused just as soon, with nothing sent.
#[test]
fn a_window_that_never_answers_is_answered_for_by_the_daemon() {
    let here = Here::new(Daemon::start_built());
    never_answering(&here);
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");

    let started = std::time::Instant::now();
    let sent = here.zeno(&["pane", "send", "--pane", "p1", "--enter", "echo while-asleep"]);
    ok(&sent);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "a send waited {:?} on a window that never answers",
        started.elapsed()
    );
    let note = complained(&sent);
    assert!(
        note.contains(&here.window) && note.contains("zeno-daemon answered instead"),
        "the send does not say the daemon answered in place of the silent window:\n{note}"
    );
    until_text(&mut control, "p1", "while-asleep\n");

    let read = here.zeno(&["pane", "read", "--pane", "p1"]);
    assert!(ok(&read).contains("echo while-asleep"), "{}", said(&read));
    let listed = ok(&here.zeno(&["window"]));
    assert!(listed.starts_with("no window answered; the zeno-daemon at"), "{listed}");

    let started = std::time::Instant::now();
    let made = ok(&here.zeno(&["pane", "new", "--pane", "p1"]));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(8),
        "a pane made while the window sleeps waited {:?}",
        started.elapsed()
    );
    ok(&here.zeno(&["pane", "close", "--pane", &made]));

    let refused = refused_with(&here.zeno(&["tab", "focus", "--next"]), 3);
    assert!(
        refused.contains("did not answer") && refused.contains("still work"),
        "a verb only a window carries out does not say the window was silent:\n{refused}"
    );
}

/// A send the daemon could not queue - the pane's program has stopped reading, and more waits
/// for it than the daemon holds - is refused, naming why, rather than reported sent with nothing
/// typed.
#[test]
fn a_send_the_daemon_could_not_queue_is_refused() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    let deaf = proto::pane_request::Create {
        command: Some(format!("{}; printf ready; sleep 120", zeno_harness::stty("raw -echo"))),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, deaf);
    until_text(&mut control, "p1", "ready");
    // Far more than the pane's queue and its terminal's buffer hold together, so the queue is
    // full however much of it the writer has moved onto the terminal.
    let mut input = zeno_harness::Input::connect(here.daemon.socket_path());
    let line = "x".repeat(256);
    for _ in 0..4096 {
        input.send(
            "p1",
            proto::input_event::Input::Send(proto::input_event::Send {
                text: line.clone(),
                ..Default::default()
            }),
        );
    }

    // The flood reaches the queue on its own connection, so the first sends may still fit.
    let refused = until_some("a send to the full pane to be refused", || {
        let sent = here.zeno(&["pane", "send", "--pane", "p1", "one more"]);
        (sent.status.code() != Some(0)).then_some(sent)
    });
    let refusal = refused_with(&refused, 1);
    assert!(
        refusal.contains("stopped reading its input") && refusal.contains("nothing was typed"),
        "{refusal}"
    );
}

/// A send the daemon typed and whose answer was then lost is not reported as refused, since a
/// refused send is safe to send again and this one may already be on the pane: it exits 4, the
/// exit that says not to repeat it.
#[test]
fn a_send_whose_answer_is_lost_may_have_been_typed() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    let relay = here.daemon.hanging_up_before_answers_where(|request| {
        matches!(
            &request.service,
            Some(proto::request::Service::Pane(proto::PaneRequest {
                request: Some(proto::pane_request::Request::Send(_)),
            }))
        )
    });

    let sent = here
        .command(&["pane", "send", "--pane", "p1", "--enter", "echo answer-lost"])
        .env("ZENO_DAEMON_SOCKET", relay.socket_path())
        .output()
        .unwrap();
    let said = refused_with(&sent, 4);
    assert!(said.contains("may have been typed"), "{said}");
    until_text(&mut control, "p1", "answer-lost\n");
}

/// With a window open, `--no-window` answers from the daemon what the window answers.
#[test]
fn the_daemon_and_the_window_say_the_same_about_a_pane() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_detecting();
    let socket = daemon.root().join("command.sock").to_string_lossy().into_owned();
    accepted(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        command_socket_path: socket.clone(),
        ..Startup::default()
    })));
    accepted(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    let mut here = Here::new(daemon);
    here.window = socket;

    let pane = until_some("the window to describe the pane the daemon holds", || {
        let window: Value =
            serde_json::from_slice(&here.zeno(&["--json", "window"]).stdout).ok()?;
        Some(window["panes"].get(0)?["pane"].as_str()?.to_string())
    });
    let mut control = here.daemon.connect();
    until_text(&mut control, &pane, "$");
    ok(&here.zeno(&["pane", "send", "--pane", &pane, "--enter", "--confirm", "echo both-ways"]));
    until_text(&mut control, &pane, "both-ways\n");

    for asked in [
        &["--json", "pane", "read", "--pane", &pane][..],
        &["--json", "pane", "read", "--pane", &pane, "--rows", "2"],
    ] {
        let through_the_window = ok(&here.zeno(asked));
        let from_the_daemon = ok(&here.zeno(&[&["--no-window"][..], asked].concat()));
        assert_eq!(through_the_window, from_the_daemon, "{asked:?}");
    }

    let windowed: Value = serde_json::from_str(&ok(&here.zeno(&["--json", "window"]))).unwrap();
    let windowless: Value =
        serde_json::from_str(&ok(&here.zeno(&["--no-window", "--json", "window"]))).unwrap();
    let described = |window: &Value| -> Vec<(Value, Value, Value)> {
        let mut panes: Vec<_> = window["panes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pane| (pane["pane"].clone(), pane["tab"].clone(), pane["state"].clone()))
            .collect();
        panes.sort_by_key(|pane| pane.0.to_string());
        panes
    };
    assert_eq!(described(&windowed), described(&windowless), "{windowed}\n{windowless}");
    assert!(windowed.get("answered_by").is_none(), "a window's answer never says it: {windowed}");
}

fn dispatch(payload: request::Payload) -> Response {
    let reply = zeno::dispatch(&Request::new(payload).encode_to_vec());
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

fn accepted(response: &Response) {
    if let Some(response::Payload::Failure(failure)) = &response.payload {
        panic!("the core refused: {}", failure.reason);
    }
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
    let line = lines
        .recv_timeout(PATIENCE)
        .unwrap_or_else(|_| panic!("timed out waiting for {what}: nothing reached the pipe"));
    serde_json::from_str(&line)
        .unwrap_or_else(|error| panic!("a watch line under --json is not JSON ({error}): {line:?}"))
}

#[test]
fn a_windowless_wait_refuses_a_named_canvas() {
    let here = Here::new(Daemon::start_built());
    let canvas = ok(&here.zeno(&["canvas", "open"]));
    let waited = here.zeno(&[
        "pane",
        "wait",
        "--pane",
        &canvas,
        "--until",
        "idle",
        "--timeout",
        "1",
        "--no-window",
    ]);
    assert_eq!(refused_with(&waited, 1), format!("zeno: pane {canvas} is a canvas"));
}

#[test]
fn a_windowless_state_watch_leaves_out_canvases() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let existing = ok(&here.zeno(&["canvas", "open"]));
    let mut watch = here.spawned(&["window", "--watch", "--no-window", "--json"]);
    let lines = lines_of(&mut watch);
    let mut seen = vec![next_json(&lines, "the first watch row")];

    let added = ok(&here.zeno(&["canvas", "open"]));
    ok(&here.zeno(&["pane", "close", "--pane", &existing]));
    ok(&here.zeno(&["pane", "close", "--pane", &added]));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    while !seen.last().is_some_and(|row| row["pane"] == "p2") {
        seen.push(next_json(&lines, "the new terminal pane"));
    }
    let _ = watch.kill();
    let _ = watch.wait();

    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[0]["pane"], "p1", "{seen:?}");
}

#[test]
fn canvases_open_write_and_read_without_a_window() {
    let here = Here::new(Daemon::start_built());
    let source = here.home.join("report.md");
    std::fs::write(&source, b"# First\n\n").unwrap();
    let source = source.to_str().unwrap();
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let terminal = snapshot(&mut control).panes[0].callsign.clone().unwrap();

    let plain =
        here.command(&["canvas", "open", source]).env_remove("ZENO_SOCKET").output().unwrap();
    let plain = ok(&plain);
    let listed = snapshot(&mut control);
    let separate =
        listed.panes.iter().find(|pane| pane.callsign.as_deref() == Some(&plain)).unwrap();
    assert!(listed.tabs.iter().any(|tab| {
        tab.tab != "t1"
            && tab
                .root
                .as_ref()
                .is_some_and(|root| zeno_harness::requests::shape(root) == separate.pane)
    }));
    assert_eq!(separate.canvas().unwrap().opened_by, None);

    let from_pane =
        |arguments: &[&str]| here.command(arguments).env("ZENO_PANE", "p1").output().unwrap();
    let split =
        from_pane(&["canvas", "open", source, "--pane", &terminal, "--left", "--no-window"]);
    let canvas = ok(&split);
    let listed = snapshot(&mut control);
    let split = listed.panes.iter().find(|pane| pane.callsign.as_deref() == Some(&canvas)).unwrap();
    assert_eq!(
        zeno_harness::requests::tab_shape(&mut control, "t1"),
        format!("[{}|p1 0.50]", split.pane),
    );
    assert_eq!(split.canvas().unwrap().opened_by.as_deref(), Some("p1"));

    std::fs::write(source, b"# Replacement\n\n").unwrap();
    let revision = from_pane(&["canvas", "write", source, "--title", "Report"]);
    assert_eq!(ok(&revision), "2");
    for read in [from_pane(&["canvas", "read"]), here.zeno(&["canvas", "read", "--pane", &canvas])]
    {
        ok(&read);
        assert_eq!(read.stdout, b"# Replacement\n\n");
    }
    let shown = here.zeno(&["window", "--json", "--no-window"]);
    let shown: Value = serde_json::from_str(&ok(&shown)).unwrap();
    let row =
        shown["panes"].as_array().unwrap().iter().find(|row| row["callsign"] == canvas).unwrap();
    assert_eq!(row["type"], "canvas");
    assert_eq!(row["content"], "web");
    assert_eq!(row["state"], "unknown");
    assert_eq!(row["canvas"], json!({ "title": "Report", "kind": "markdown", "revision": 2 }));

    let another = ok(&from_pane(&["canvas", "open", source, "--tab"]));
    let ambiguous = refused_with(&from_pane(&["canvas", "write", source]), 1);
    assert!(ambiguous.contains("multiple canvases"), "{ambiguous}");
    assert!(ambiguous.contains(&canvas) && ambiguous.contains(&another), "{ambiguous}");
    let no_opener = refused_with(&here.zeno(&["canvas", "read"]), 1);
    assert!(no_opener.contains("no opening pane") && no_opener.contains(&plain), "{no_opener}");
}

#[test]
fn windowless_canvas_open_refuses_placement_that_needs_a_window() {
    let here = Here::new(Daemon::start_built());
    for (arguments, expected) in [
        (&["canvas", "open", "--focus"][..], "--focus needs a window"),
        (&["canvas", "open", "--pane", "p1", "--daemon", "devenv"], "--daemon needs a window"),
        (&["canvas", "open", "--tab", "--pane", "pcanvas"], "pcanvas"),
        // Only a window knows `canvas_policy` and `open_urls`.
        (&["canvas", "open", "--tab", "https://example.com/"], "a URL canvas needs a window"),
    ] {
        let reason = refused_with(&here.zeno(arguments), 1);
        assert!(reason.contains(expected), "{reason}");
    }
    assert!(snapshot(&mut here.daemon.connect()).panes.is_empty());
}

/// Only the window drawing a canvas can picture it, so with none open the command says so and
/// writes nothing, rather than leaving an empty or stale file behind.
#[test]
fn windowless_canvas_screenshot_is_refused_and_writes_nothing() {
    let here = Here::new(Daemon::start_built());
    let out = here.daemon.root().join("page.png");
    let out = out.to_str().unwrap();
    let reason =
        refused_with(&here.zeno(&["canvas", "screenshot", "--pane", "p1", "--out", out]), 1);
    assert!(reason.contains("canvas screenshot needs a window"), "{reason}");
    assert!(!std::path::Path::new(out).exists());
}

#[test]
fn windowless_canvas_scroll_is_refused() {
    let here = Here::new(Daemon::start_built());
    let reason = refused_with(&here.zeno(&["canvas", "scroll", "--pane", "p1", "--to", "top"]), 1);
    assert!(reason.contains("canvas scroll needs a window"), "{reason}");
}

#[test]
fn windowless_window_screenshot_is_refused_and_writes_nothing() {
    let here = Here::new(Daemon::start_built());
    let out = here.daemon.root().join("window.png");
    let out = out.to_str().unwrap();
    let reason = refused_with(&here.zeno(&["window", "screenshot", "--out", out]), 1);
    assert!(reason.contains("window screenshot needs a window"), "{reason}");
    assert!(!std::path::Path::new(out).exists());
}

#[test]
fn windowless_canvas_commands_gate_on_the_daemon_protocol() {
    let here = Here::new(Daemon::start_built());
    make(&mut here.daemon.connect(), create("p1", in_new_tab("t1")));
    let relay = here.daemon.saying_protocol_minor(16);
    for arguments in [
        &["canvas", "open", "--tab"][..],
        &["canvas", "write", "--pane", "p1"],
        &["canvas", "read", "--pane", "p1", "--json"],
    ] {
        let run = here
            .command(arguments)
            .env("ZENO_DAEMON_SOCKET", relay.socket_path())
            .output()
            .unwrap();
        let reason = refused_with(&run, 1);
        assert!(reason.contains("speaks protocol 1.16"), "{reason}");
    }
}

#[test]
fn pane_color_with_no_window_updates_both_window_outputs() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let callsign = snapshot(&mut control).panes[0].callsign.clone().unwrap();
    let set = proto::tab_request::SetColor {
        tab: "t1".to_string(),
        color: Some(proto::TabColor { value: Some("blue".to_string()), generation: 1 }),
    };
    expect(
        &mut control,
        zeno_harness::requests::tab(proto::tab_request::Request::SetColor(set)),
        proto::Outcome::Done,
    );
    ok(&here.zeno(&["pane", "color", "--pane", &callsign, "#A1B2C3"]));
    let text = ok(&here.zeno(&["window"]));
    assert!(text.contains("color=blue") && text.contains("color=#a1b2c3"), "{text}");
    let window =
        || -> Value { serde_json::from_str(&ok(&here.zeno(&["window", "--json"]))).unwrap() };
    assert_eq!(window()["tabs"][0]["color"], "blue");
    assert_eq!(window()["panes"][0]["color"], "#a1b2c3");
    ok(&here.zeno(&["pane", "color", "--pane", &callsign, "none"]));
    assert_eq!(window()["panes"][0]["color"], Value::Null);

    let relay = here.daemon.saying_protocol_minor(17);
    let refused = here
        .command(&["pane", "color", "--pane", "p1", "red"])
        .env("ZENO_DAEMON_SOCKET", relay.socket_path())
        .output()
        .unwrap();
    let reason = refused_with(&refused, 1);
    assert!(reason.contains("speaks protocol 1.17"), "{reason}");
    assert_eq!(window()["panes"][0]["color"], Value::Null);
}

#[test]
fn a_windowless_canvas_write_with_no_answer_lands_once() {
    let here = Here::new(Daemon::start_built());
    let canvas = ok(&here.zeno(&["canvas", "open"]));
    let relay = here.daemon.hanging_up_before_answers_where(|request| {
        matches!(
            request.service,
            Some(proto::request::Service::Pane(proto::PaneRequest {
                request: Some(proto::pane_request::Request::WriteCanvas(_)),
            }))
        )
    });
    let write = here
        .command(&["canvas", "write", "--pane", &canvas, "--title", "Once"])
        .env("ZENO_DAEMON_SOCKET", relay.socket_path())
        .output()
        .unwrap();
    refused_with(&write, 4);
    let read = here.zeno(&["canvas", "read", "--pane", &canvas, "--json"]);
    let read: Value = serde_json::from_str(&ok(&read)).unwrap();
    assert_eq!(read, json!({ "kind": "markdown", "title": "Once", "revision": 2 }));
}

/// An agent finds out its page is broken from `read --json`, wherever it runs: the daemon keeps
/// what the window that drew the page reported, and the command asks the daemon.
#[test]
fn a_windowless_canvas_read_prints_the_script_errors_a_window_reported() {
    use proto::canvas_script_error::Kind;
    let here = Here::new(Daemon::start_built());
    let source = here.home.join("page.html");
    std::fs::write(&source, "<script>let = ;</script>").unwrap();
    let canvas = ok(&here.zeno(&["canvas", "open", source.to_str().unwrap()]));
    let read = |here: &Here| -> Value {
        let read = here.zeno(&["canvas", "read", "--pane", &canvas, "--json"]);
        serde_json::from_str(&ok(&read)).unwrap()
    };
    assert_eq!(
        read(&here),
        json!({ "kind": "html", "title": "", "revision": 1, "script_errors": null }),
        "no window has drawn the page"
    );

    let mut window = here.daemon.connect();
    let held = snapshot(&mut window);
    let pane = held.panes.iter().find(|record| record.canvas().is_some()).unwrap().pane.clone();
    let mut report = |errors: Vec<proto::CanvasScriptError>, truncated: bool| {
        let report = proto::ReportCanvasScriptErrors {
            pane: pane.clone(),
            revision: 1,
            script_errors: Some(proto::CanvasScriptErrors { errors, truncated }),
        };
        let report = session_request::Request::ReportCanvasScriptErrors(report);
        expect(&mut window, session(report), proto::Outcome::Done);
    };
    report(Vec::new(), false);
    assert_eq!(read(&here)["script_errors"], json!([]), "the page loaded and nothing failed");

    let error = |kind: Kind, message: &str, source: &str| proto::CanvasScriptError {
        kind: kind.into(),
        message: message.into(),
        line: 1,
        column: 13,
        source: source.into(),
    };
    report(
        vec![
            error(Kind::Parse, "SyntaxError: Unexpected token '='", ""),
            error(Kind::Exception, "ReferenceError: Can't find variable: chart", ""),
            error(Kind::Rejection, "Error: no data", "https://example.com/app.js"),
            error(
                Kind::Load,
                "could not load https://example.com/lib.js",
                "https://example.com/lib.js",
            ),
        ],
        true,
    );
    let read = read(&here);
    assert_eq!(
        read["script_errors"],
        json!([
            { "kind": "parse", "message": "SyntaxError: Unexpected token '='",
              "line": 1, "column": 13, "source": "" },
            { "kind": "exception", "message": "ReferenceError: Can't find variable: chart",
              "line": 1, "column": 13, "source": "" },
            { "kind": "rejection", "message": "Error: no data",
              "line": 1, "column": 13, "source": "https://example.com/app.js" },
            { "kind": "load", "message": "could not load https://example.com/lib.js",
              "line": 1, "column": 13, "source": "https://example.com/lib.js" },
        ])
    );
    assert_eq!(read["script_errors_truncated"], json!(true));
}

#[test]
fn a_windowless_canvas_image_exports_original_bytes_and_metadata() {
    let here = Here::new(Daemon::start_built());
    let image = include_bytes!("../../../zeno-daemon/tests/fixtures/canvas/pixel.png");
    let source = here.home.join("source.png");
    let dest = here.home.join("export.png");
    std::fs::write(&source, image).unwrap();
    std::fs::write(&dest, b"previous output").unwrap();
    let canvas = ok(&here.zeno(&["canvas", "open", source.to_str().unwrap()]));
    let exported = here.zeno(&[
        "canvas",
        "read",
        "--pane",
        &canvas,
        "--output",
        dest.to_str().unwrap(),
        "--json",
    ]);
    let metadata: Value = serde_json::from_str(&ok(&exported)).unwrap();
    assert_eq!(
        metadata,
        json!({ "kind": "image", "image_type": "image/png", "title": "", "revision": 1 })
    );
    assert_eq!(std::fs::read(&dest).unwrap(), image);

    let refused =
        here.zeno(&["canvas", "read", "--pane", "pcanvas", "--output", dest.to_str().unwrap()]);
    refused_with(&refused, 1);
    assert_eq!(std::fs::read(dest).unwrap(), image);
}

#[test]
fn canvas_output_leaves_parent_components_and_trailing_slashes_to_the_filesystem() {
    let here = Here::new(Daemon::start_built());
    let top = here.home.join("report.md");
    let real = here.home.join("project/report.md");
    let under_link = here.home.join("project/subdir");
    std::fs::create_dir_all(&under_link).unwrap();
    std::os::unix::fs::symlink(&under_link, here.home.join("link")).unwrap();
    std::fs::write(&top, b"Top").unwrap();
    std::fs::write(&real, b"Project").unwrap();
    let canvas = ok(&here.zeno(&["canvas", "open", real.to_str().unwrap()]));
    std::fs::write(&real, b"Old project report").unwrap();
    let read_to = |path: &str| {
        here.command(&["canvas", "read", "--pane", &canvas, "--output", path])
            .current_dir(&here.home)
            .output()
            .unwrap()
    };
    ok(&read_to("link/../report.md"));
    assert_eq!(std::fs::read(&real).unwrap(), b"Project");
    assert_eq!(std::fs::read(&top).unwrap(), b"Top");
    let refused = refused_with(&read_to("report.md/"), 1);
    assert!(refused.contains("report.md/"), "{refused}");
    assert_eq!(std::fs::read(top).unwrap(), b"Top");
}

/// A daemon that takes a request to make a pane and hangs up may have made it, under the id the
/// CLI minted and sent: the CLI says which, as a window does, rather than invite a second one.
#[test]
fn a_pane_new_the_daemon_never_answers_names_the_pane_it_may_have_made() {
    use std::os::unix::net::UnixListener;
    let root = std::env::temp_dir().join(format!("zeno-hangs-up-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("home/state")).unwrap();
    let socket = root.join("daemon.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = proto::connection::receive::<proto::Hello>(&mut stream);
            let welcome =
                proto::Welcome { protocol: Some(proto::version::PROTOCOL), ..Default::default() };
            let answer =
                proto::HelloAnswer { answer: Some(proto::hello_answer::Answer::Welcome(welcome)) };
            let _ = proto::connection::send(&mut stream, &answer);
            // Takes the request, then hangs up without a word.
            let _ = proto::connection::receive::<proto::Request>(&mut stream);
        }
    });

    let made = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["--json", "pane", "new"])
        .env_clear()
        .env("HOME", root.join("home"))
        .env("ZENO_HOME", root.join("home"))
        .env("ZENO_SOCKET", root.join("quit.sock"))
        .env("ZENO_DAEMON_SOCKET", &socket)
        .stdin(Stdio::null())
        .output()
        .expect("the zeno binary runs");
    let error: Value = serde_json::from_str(&complained(&made)).unwrap();
    assert_eq!(made.status.code(), Some(4), "{error}");
    let pane = error["pane"].as_str().unwrap_or_else(|| panic!("names the pane: {error}"));
    let said = error["error"].as_str().unwrap_or_default();
    assert!(
        said.contains(&format!("make pane {pane}")) && said.contains("may make a second one"),
        "{said}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn window_new_focus_and_close_work_with_the_app_absent() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::SetMachineLinks(proto::SetMachineLinks::default())),
        proto::Outcome::Done,
    );
    let first = ok(&here.zeno(&["--no-window", "window", "new"]));
    let second = ok(&here.zeno(&["window", "new"]));
    assert_eq!(first.trim(), "window-1");
    assert_eq!(second.trim(), "window-2");
    assert_eq!(ok(&here.zeno(&["window", "close", "window-2"])).trim(), "window-2");
    let wrong = here.zeno(&["--socket", "another-window.sock", "window", "focus", "window-2"]);
    assert!(refused_with(&wrong, 1).contains("ZENO_DAEMON_SOCKET"));
    assert_eq!(ok(&here.zeno(&["window", "focus", "window-2"])).trim(), "window-2");
    assert_eq!(snapshot(&mut control).panes.len(), 2);

    if cfg!(target_os = "macos") {
        ok(&here.zeno(&[
            "window",
            "set-frame",
            "window-2",
            "--x",
            "-120",
            "--y",
            "0",
            "--width",
            "800",
            "--height",
            "600",
        ]));
    }
}

#[test]
fn window_forget_refuses_live_work_and_removes_idle_shells() {
    let here = Here::new(Daemon::start_detecting());
    let mut control = here.daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::SetMachineLinks(proto::SetMachineLinks::default())),
        proto::Outcome::Done,
    );
    ok(&here.zeno(&["window", "new"]));
    ok(&here.zeno(&["window", "new"]));
    let forget = || here.zeno(&["window", "forget", "window-2"]);
    assert!(refused_with(&forget(), 1).contains("open"));
    let window = snapshot(&mut control).workspace.unwrap().windows.remove(1);
    let pane_id = window.tabs[0].regions[0].pane.as_deref().unwrap();
    let neighbor = "unused-shell";
    make(&mut control, create(neighbor, beside(pane_id, proto::Side::Right)));
    here.daemon.run_agent(pane_id);
    ok(&here.zeno(&["window", "close", "window-2"]));
    assert!(refused_with(&forget(), 1).contains("agent"));
    assert_eq!(snapshot(&mut control).panes.len(), 3);

    here.daemon.type_into(pane_id, "quit");
    zeno_harness::until(
        "the agent to leave",
        || {
            snapshot(&mut control)
                .panes
                .iter()
                .any(|pane| pane.pane == pane_id && pane.harness.is_none() && pane.rest.is_some())
        },
        (),
    );
    here.daemon.type_into(pane_id, "sleep 60");
    zeno_harness::until(
        "sleep to be running",
        || {
            snapshot(&mut control).panes.iter().any(|pane| {
                pane.pane == pane_id
                    && pane
                        .program_status
                        .iter()
                        .any(|status| status.state() == proto::program_status::State::Working)
            })
        },
        (),
    );
    assert!(refused_with(&forget(), 1).contains("running"));
    assert_eq!(snapshot(&mut control).panes.len(), 3);

    ok(&here.zeno(&["pane", "send", "--pane", pane_id, "--key", "ctrl+c"]));
    zeno_harness::until(
        "the shell to come to rest",
        || {
            snapshot(&mut control)
                .panes
                .iter()
                .any(|pane| pane.pane == pane_id && pane.rest.is_some())
        },
        (),
    );
    assert_eq!(ok(&forget()), "window-2");
    let held = snapshot(&mut control);
    assert_eq!(held.panes.len(), 1);
    assert_eq!(held.workspace.unwrap().windows.len(), 1);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "walks headless pane new/set-rect/move/float/tile and --pane context resolution"
)]
fn floating_pane_verbs_work_with_the_app_absent() {
    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::SetMachineLinks(proto::SetMachineLinks::default())),
        proto::Outcome::Done,
    );
    assert_eq!(ok(&here.zeno(&["window", "new"])).trim(), "window-1");

    let workspace = |control: &mut zeno_harness::Control| -> proto::WorkspaceSnapshot {
        let asked = expect(
            control,
            session(session_request::Request::Workspace(proto::WorkspaceRequest {
                base_rev: None,
                ask: Some(proto::workspace_request::Ask::Get(proto::workspace_request::Get {})),
            })),
            proto::Outcome::Done,
        );
        let Some(proto::answer::Detail::Workspace(ws)) = asked.answer.detail else {
            panic!("expected workspace snapshot");
        };
        ws
    };

    // 1. Create a window-scoped floating pane via CLI.
    let made = ok(&here.zeno(&[
        "pane",
        "new",
        "--floating",
        "--scope",
        "window",
        "--rect",
        "0.125",
        "0.125",
        "0.5",
        "0.5",
        "--name",
        "scratch",
        "--quiet",
    ]));
    let scratch = made.trim().to_string();
    let ws = workspace(&mut control);
    assert_eq!(ws.windows[0].floating.len(), 1);
    let pane_id = ws.windows[0].floating[0].pane_id.clone();
    let snap = snapshot(&mut control);
    let record = snap.panes.iter().find(|p| p.pane == pane_id).expect("new pane in snapshot");
    assert_eq!(record.callsign.as_deref(), Some(scratch.as_str()));
    assert_eq!(ws.windows[0].floating[0].bounds.unwrap().x_fraction.to_bits(), 0.125_f32.to_bits());

    // 2. Resize it with `pane set-rect`.
    ok(&here.zeno(&[
        "pane", "set-rect", &scratch, "--x", "0.25", "--y", "0.25", "--width", "0.5", "--height",
        "0.5",
    ]));
    let ws = workspace(&mut control);
    assert_eq!(ws.windows[0].floating[0].bounds.unwrap().x_fraction.to_bits(), 0.25_f32.to_bits());

    // 3. Minimize & restore with `pane move --minimized` / `--restore`.
    ok(&here.zeno(&["pane", "move", &scratch, "--minimized"]));
    assert!(workspace(&mut control).windows[0].floating[0].minimized);
    ok(&here.zeno(&["pane", "move", &scratch, "--restore"]));
    assert!(!workspace(&mut control).windows[0].floating[0].minimized);

    // 4. Tile it back with `pane tile`, then float over window again with `pane float --scope`,
    //    minimize & update bounds via `pane float`, and tile via `pane move --tiled`.
    ok(&here.zeno(&["pane", "tile", &scratch]));
    assert!(workspace(&mut control).windows[0].floating.is_empty());

    ok(&here.zeno(&[
        "pane", "float", &scratch, "--scope", "window", "--bounds", "0.125", "0.125", "0.75", "0.5",
    ]));
    let ws = workspace(&mut control);
    assert_eq!(ws.windows[0].floating.len(), 1);
    assert_eq!(
        ws.windows[0].floating[0].bounds.unwrap().width_fraction.to_bits(),
        0.75_f32.to_bits()
    );

    ok(&here.zeno(&["pane", "float", &scratch, "--minimize"]));
    assert!(workspace(&mut control).windows[0].floating[0].minimized);
    ok(&here.zeno(&["pane", "float", &scratch, "--restore"]));
    assert!(!workspace(&mut control).windows[0].floating[0].minimized);
    ok(&here.zeno(&["pane", "float", &scratch, "--bounds", "0.25", "0.125", "0.5", "0.75"]));
    assert_eq!(
        workspace(&mut control).windows[0].floating[0].bounds.unwrap().height_fraction.to_bits(),
        0.75_f32.to_bits()
    );

    ok(&here.zeno(&["pane", "move", &scratch, "--tiled"]));
    assert!(workspace(&mut control).windows[0].floating.is_empty());

    // 5. `pane new --floating --rect ... --pane REF` targets REF's tab and directory rather than
    //    the active tab, and refuses an unknown `--pane`.
    let first_tab = workspace(&mut control).windows[0].active_tab.clone().expect("active tab");
    let bg_dir = here.home.join("bg-dir");
    std::fs::create_dir_all(&bg_dir).unwrap();
    let bg_pane =
        ok(&here.zeno(&["tab", "new", "--cwd", bg_dir.to_str().unwrap()])).trim().to_string();
    let bg_tab =
        workspace(&mut control).windows[0].tabs.last().expect("new tab for bg_pane").id.clone();
    assert_ne!(bg_tab, first_tab);
    ok(&here.zeno(&["tab", "focus", &first_tab]));
    assert_eq!(workspace(&mut control).windows[0].active_tab.as_deref(), Some(first_tab.as_str()));
    let tab_float = ok(&here.zeno(&[
        "pane",
        "new",
        "--floating",
        "--rect",
        "0.125",
        "0.125",
        "0.5",
        "0.5",
        "--pane",
        &bg_pane,
    ]))
    .trim()
    .to_string();
    let snap = snapshot(&mut control);
    let made_record = snap
        .panes
        .iter()
        .find(|p| p.callsign.as_deref() == Some(tab_float.as_str()))
        .expect("tab float pane in snapshot");
    let expected_dir = std::fs::canonicalize(&bg_dir).unwrap_or(bg_dir);
    assert_eq!(made_record.directory, expected_dir.to_string_lossy());
    let tab_record = snap.tabs.iter().find(|t| t.tab == bg_tab).expect("background tab in daemon");
    assert!(
        tab_record.floating.as_ref().is_some_and(|f| f.panes.iter().any(|entry| {
            matches!(&entry.member, Some(proto::floating_pane::Member::Pane(id)) if id == &made_record.pane)
        })),
        "expected {tab_float} ({}) to float in background tab {bg_tab}, got {:?}",
        made_record.pane,
        tab_record.floating
    );

    let missing = here.zeno(&[
        "pane",
        "new",
        "--floating",
        "--rect",
        "0.125",
        "0.125",
        "0.5",
        "0.5",
        "--pane",
        "no-such-pane",
    ]);
    assert!(refused_with(&missing, 1).contains("no pane called no-such-pane"));
}

/// A daemon keeping a workspace with `window-1` open in it, and no app.
fn workstation() -> (Here, zeno_harness::Control) {
    workstation_on(Daemon::start_built())
}

fn workstation_on(daemon: Daemon) -> (Here, zeno_harness::Control) {
    let here = Here::new(daemon);
    let mut control = here.daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::SetMachineLinks(proto::SetMachineLinks::default())),
        proto::Outcome::Done,
    );
    assert_eq!(ok(&here.zeno(&["window", "new"])).trim(), "window-1");
    (here, control)
}

#[test]
fn a_daemon_created_window_can_be_addressed_as_soon_as_it_is_printed() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    use zeno::proto::{Failure, Ok as Accepted, OtherWindow, Window, frame};

    let (here, _) = workstation();
    let listener = UnixListener::bind(here.home.join("state/command-123.sock")).unwrap();
    std::thread::spawn(move || {
        let mut registered = false;
        for mut stream in listener.incoming().map(Result::unwrap) {
            let bytes = frame::read_frame(&mut stream, frame::LARGEST_MESSAGE).unwrap();
            let request = Request::decode(bytes.as_slice()).unwrap();
            let target = request.window == "window-2";
            let answer = match request.payload {
                Some(request::Payload::ReadWindow(_)) if target && !registered => {
                    registered = true;
                    response::Payload::Failure(Failure {
                        reason: "this Zeno has no window called window-2".into(),
                        ..Failure::default()
                    })
                }
                Some(request::Payload::ReadWindow(_)) => {
                    let mut listed = OtherWindow { name: "window-2".into(), ..Default::default() };
                    if registered {
                        listed.pid = 123;
                    }
                    response::Payload::Window(Window {
                        name: if target { "window-2" } else { "window-1" }.into(),
                        install: zeno_daemon_proto::install::INSTALL.into(),
                        windows: (!target).then_some(listed).into_iter().collect(),
                        view: Some(Box::new(zeno::proto::ViewChanged {
                            tab_id: if target { "second" } else { "first" }.into(),
                            ..Default::default()
                        })),
                        ..Default::default()
                    })
                }
                Some(request::Payload::RenameTab(_)) if target && registered => {
                    response::Payload::Ok(Accepted::default())
                }
                _ => response::Payload::Failure(Failure {
                    reason: "this Zeno has no window called window-2".into(),
                    ..Failure::default()
                }),
            };
            frame::write_frame(&mut stream, &Response { payload: Some(answer) }.encode_to_vec())
                .unwrap();
            let _ = stream.read_to_end(&mut Vec::new());
        }
    });

    let outside = |args: &[&str]| here.command(args).env_remove("ZENO_SOCKET").output().unwrap();
    let opened = ok(&outside(&["window", "new", "--daemon", "local"]));
    assert_eq!(opened, "window-2");
    ok(&outside(&["--window", &opened, "tab", "rename", "Window Management Demo"]));
}

fn workspace(control: &mut zeno_harness::Control) -> proto::WorkspaceSnapshot {
    let asked = expect(
        control,
        session(session_request::Request::Workspace(proto::WorkspaceRequest {
            base_rev: None,
            ask: Some(proto::workspace_request::Ask::Get(proto::workspace_request::Get {})),
        })),
        proto::Outcome::Done,
    );
    let Some(proto::answer::Detail::Workspace(workspace)) = asked.answer.detail else {
        panic!("expected workspace snapshot");
    };
    workspace
}

fn pane_called(control: &mut zeno_harness::Control, callsign: &str) -> proto::Pane {
    let snapshot = snapshot(control);
    let found = snapshot.panes.into_iter().find(|pane| pane.callsign.as_deref() == Some(callsign));
    found.unwrap_or_else(|| panic!("no pane called {callsign}"))
}

/// The tab whose floats hold `pane`, as its daemon records it.
fn floats_in(control: &mut zeno_harness::Control, pane: &str) -> Option<String> {
    use proto::floating_pane::Member;
    let holds = |tab: &proto::Tab| {
        tab.floating.as_ref().is_some_and(|floating| {
            floating
                .panes
                .iter()
                .any(|entry| matches!(&entry.member, Some(Member::Pane(id)) if id == pane))
        })
    };
    snapshot(control).tabs.into_iter().find(holds).map(|tab| tab.tab)
}

#[test]
fn focusing_a_hidden_pane_with_no_window_says_how_to_bring_it_back() {
    let (here, _control) = workstation();
    let hidden = ok(&here.zeno(&["tab", "new"]));
    ok(&here.zeno(&["pane", "hide", &hidden]));

    let refused = refused_with(&here.zeno(&["focus", &hidden]), 1);
    assert!(refused.contains("is hidden") && refused.contains("zeno pane show"), "{refused}");
}

#[test]
fn a_pane_floating_over_its_window_is_arranged_with_no_window_as_the_app_arranges_it() {
    let (here, mut control) = workstation();
    let float = || ok(&here.zeno(&["pane", "new", "--floating", "--scope", "window"]));
    let (first, second) = (float(), float());
    let first_id = pane_called(&mut control, &first).pane;
    let second_id = pane_called(&mut control, &second).pane;
    let stack = |control: &mut zeno_harness::Control| -> Vec<String> {
        let mut floats = workspace(control).windows[0].floating.clone();
        floats.sort_by_key(|entry| entry.z_order);
        floats.into_iter().map(|entry| entry.pane_id).collect()
    };
    assert_eq!(stack(&mut control), [first_id.clone(), second_id.clone()]);

    ok(&here.zeno(&["pane", "float", &first, "--raise"]));
    assert_eq!(stack(&mut control), [second_id.clone(), first_id.clone()]);
    ok(&here.zeno(&["pane", "float", &first, "--lower"]));
    assert_eq!(stack(&mut control), [first_id.clone(), second_id.clone()]);

    let refused = refused_with(&here.zeno(&["pane", "float", &first]), 1);
    assert!(refused.contains("already floats over its window"), "{refused}");
    assert_eq!(stack(&mut control), [first_id.clone(), second_id.clone()]);

    ok(&here.zeno(&["pane", "float", &first, "--scope", "tab"]));
    assert_eq!(stack(&mut control), [second_id]);
    assert!(floats_in(&mut control, &first_id).is_some(), "{first} floats in no tab");
}

/// A split nobody has selected, in a tab nobody is looking at: the pane an agent runs in.
#[test]
fn a_float_made_from_a_background_split_stays_with_that_split() {
    let (here, mut control) = workstation();
    let tab_of =
        |control: &mut zeno_harness::Control| workspace(control).windows[0].active_tab.clone();
    let shown = tab_of(&mut control).expect("the first tab");
    let selected = ok(&here.zeno(&["tab", "new", "--focus"]));
    let home = tab_of(&mut control).expect("the tab just made");
    assert_ne!(home, shown);
    let split = ok(&here.zeno(&["pane", "new", "--pane", &selected]));
    let split = pane_called(&mut control, &split).pane;
    ok(&here.zeno(&["tab", "focus", &shown]));

    let place = ["pane", "new", "--floating", "--rect", "0.125", "0.125", "0.5", "0.5"];
    let implied = here.command(&place).env("ZENO_PANE", &split).output().unwrap();
    let implied = pane_called(&mut control, &ok(&implied)).pane;
    assert_eq!(floats_in(&mut control, &implied).as_ref(), Some(&home), "from $ZENO_PANE");

    let named = here.zeno(&[&place[..], &["--pane", &split]].concat());
    let named = pane_called(&mut control, &ok(&named)).pane;
    assert_eq!(floats_in(&mut control, &named).as_ref(), Some(&home), "from --pane");

    assert_eq!(ok(&here.zeno(&["window", "new"])).trim(), "window-2");
    let over = here
        .command(&["pane", "new", "--floating", "--scope", "window"])
        .env("ZENO_PANE", &split)
        .output()
        .unwrap();
    let over = pane_called(&mut control, &ok(&over)).pane;
    let window = workspace(&mut control)
        .windows
        .into_iter()
        .find(|window| window.floating.iter().any(|entry| entry.pane_id == over))
        .map(|window| window.window_id);
    assert_eq!(window.as_deref(), Some("window-1"), "over the window holding the split");
}

/// A pane made from another takes that pane's directory, which a type that runs no program is
/// refused when somebody names one.
#[test]
fn a_pane_of_a_type_floats_beside_the_pane_it_is_made_from() {
    let types = [("ZENO_DAEMON_TEST_TYPES", "1")];
    let (here, mut control) =
        workstation_on(Daemon::start_with(zeno_harness::built_daemon(), &types));
    let directory = here.home.join("work");
    std::fs::create_dir_all(&directory).unwrap();
    let from = ok(&here.zeno(&["tab", "new", "--focus", "--cwd", directory.to_str().unwrap()]));
    let from = pane_called(&mut control, &from);

    let mut floated = |given: &[&str], over: &[&str]| {
        let new = [&["pane", "new", "--type"][..], given, &["--floating"], over].concat();
        let made = here.command(&new).env("ZENO_PANE", &from.pane).output().unwrap();
        pane_called(&mut control, &ok(&made))
    };
    for over in [
        &["--rect", "0.125", "0.125", "0.5", "0.5"][..],
        &["--scope", "window"],
        &["--scope", "tab", "--minimized"],
    ] {
        let rows = floated(&["test.row", "text=a"], over);
        assert_eq!((rows.r#type.unwrap().name.as_str(), &*rows.directory), ("test.row", ""));
    }
    let shell = floated(&["terminal"], &["--scope", "window"]);
    assert_eq!(shell.directory, from.directory);
}

/// An SSH machine's daemon keeps no windows, only that its pane floats over one elsewhere.
#[test]
fn a_float_over_another_machines_window_is_refused_where_its_window_is_not_kept() {
    use proto::window_float_request::{Ask, Float};

    let here = Here::new(Daemon::start_built());
    let mut control = here.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let float = proto::WindowFloatRequest {
        ask: Some(Ask::Float(Float {
            pane: "p1".into(),
            workstation_daemon: "the-laptop".into(),
            window_id: "window-1".into(),
            rev: 1,
        })),
    };
    expect(
        &mut control,
        session(session_request::Request::WindowFloat(float)),
        proto::Outcome::Done,
    );

    let floated = refused_with(&here.zeno(&["pane", "float", "p1"]), 1);
    assert!(floated.contains("already floats over its window"), "{floated}");
    let raised = refused_with(&here.zeno(&["pane", "float", "p1", "--raise"]), 1);
    assert!(raised.contains("the machine running Zeno's app"), "{raised}");
}

/// The SSH machine's daemon sends what it cannot place to the workstation's, which would take
/// a bare float to mean the window's active tab.
#[test]
fn a_float_over_another_machines_window_stays_there_when_the_two_are_linked() {
    use proto::msg_request::{Caller, Peer, Request as Asked};

    let (desk, mut control) = workstation();
    let away = Here::new(Daemon::start_built());
    let mut far = away.daemon.connect();
    make(&mut far, create("p1", in_new_tab("t1")));
    let mut link = desk.daemon.connect();
    let socket = away.daemon.socket_path().display().to_string();
    link.send(proto::request::Service::Msg(proto::MsgRequest {
        caller: Some(Caller { as_name: Some("app".into()), ..Caller::default() }),
        request: Some(Asked::Peer(Peer { name: "far".into(), socket })),
    }));
    let over_window = ["pane", "float", "p1", "--scope", "window"];
    until_some("the far pane to float over the window", || {
        away.zeno(&over_window).status.success().then_some(())
    });
    let mut floating = || -> Vec<String> {
        let window = workspace(&mut control).windows.remove(0);
        window.floating.into_iter().map(|entry| entry.pane_id).collect()
    };
    assert_eq!(floating(), ["p1"]);

    let refused = refused_with(&away.zeno(&["pane", "float", "p1"]), 1);
    assert!(refused.contains("already floats over its window"), "{refused}");
    assert_eq!(floating(), ["p1"]);

    ok(&away.zeno(&["pane", "float", "p1", "--scope", "tab"]));
    assert!(floating().is_empty(), "{:?}", floating());
}

#[test]
fn a_float_over_a_tab_does_not_open_on_top_of_one_over_its_window() {
    let (here, mut control) = workstation();
    let over_window = ok(&here.zeno(&["pane", "new", "--floating", "--scope", "window"]));
    let tiled = ok(&here.zeno(&["tab", "new"]));
    let over_tab = ok(&here.zeno(&["pane", "new", "--floating", "--pane", &tiled]));

    let over_window = pane_called(&mut control, &over_window).pane;
    let over_tab = pane_called(&mut control, &over_tab).pane;
    let window = workspace(&mut control).windows.remove(0);
    let first = window.floating.iter().find(|float| float.pane_id == over_window).unwrap().bounds;
    let tab = floats_in(&mut control, &over_tab).expect("the new pane floats over its tab");
    let tabs = snapshot(&mut control).tabs;
    let floats = tabs.into_iter().find(|held| held.tab == tab).unwrap().floating.unwrap();
    let (first, second) = (first.unwrap(), floats.panes[0].bounds.unwrap());
    assert!(
        second.x_fraction > first.x_fraction && second.y_fraction > first.y_fraction,
        "{first:?}, then {second:?}"
    );
}
