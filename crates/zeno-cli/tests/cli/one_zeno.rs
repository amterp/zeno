//! `--socket` names a window, and everything a command then asks is asked of that window's Zeno,
//! though the pane it runs in belongs to another.

use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};

use prost::Message as _;
use serde_json::{Value, json};
use zeno_harness::Daemon;
use zeno_proto::request::Payload;
use zeno_proto::{Failure, Machine, Request, Response, SplitPane, Window, frame, response};

/// Two Zenos: the one whose pane the command runs in, and another, whose daemon alone knows the
/// test types and whose window listens on `window`.
struct Two {
    own: Daemon,
    other: Daemon,
    window: String,
    /// The panes that the other window was asked to make. It makes none.
    asked: Receiver<SplitPane>,
}

impl Two {
    fn new() -> Two {
        let types = [("ZENO_DAEMON_TEST_TYPES", "1")];
        let own = Daemon::start(zeno_harness::built_daemon());
        let other = Daemon::start_with(zeno_harness::built_daemon(), &types);
        let window = other.root().join("app.sock");
        let asked = window_at(&window, other.socket_path());
        let window = window.display().to_string();
        Two { own, other, window, asked }
    }

    /// Runs `zeno` in a pane of the own Zeno, naming the other's window.
    fn zeno(&self, arguments: &[&str]) -> Output {
        command(&self.own).args(["--socket", &self.window]).args(arguments).output().unwrap()
    }

    /// Makes a pane on the other daemon and returns its id.
    fn made(&self, arguments: &[&str]) -> String {
        let new = ["pane", "new", "--no-window", "--json"];
        let ran = command(&self.other).args(new).args(arguments).output().unwrap();
        let made: Value = serde_json::from_str(&ok(&ran)).unwrap();
        made["pane"].as_str().unwrap_or_else(|| panic!("{made}")).to_string()
    }
}

/// `zeno` in an environment that names this daemon, and a home of its own.
fn command(daemon: &Daemon) -> Command {
    let home = daemon.root().join("no-window-here");
    std::fs::create_dir_all(home.join("state")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeno"));
    command
        .env_clear()
        .env("HOME", &home)
        .env("ZENO_HOME", &home)
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .stdin(Stdio::null());
    command
}

/// A window listening at `path` that says it is attached to the daemon at `daemon`. Returns the
/// panes it is asked to make.
fn window_at(path: &Path, daemon: &Path) -> Receiver<SplitPane> {
    answering(path, Window { knows_pane_types: true, ..attached_to(daemon) })
}

fn attached_to(daemon: &Path) -> Window {
    Window {
        name: "window-1".to_string(),
        install: zeno_daemon_proto::install::INSTALL.to_string(),
        daemons: vec![Machine {
            socket: daemon.display().to_string(),
            daemon_id: "local".to_string(),
            ..Machine::default()
        }],
        ..Window::default()
    }
}

fn answering(path: &Path, window: Window) -> Receiver<SplitPane> {
    let listener = UnixListener::bind(path).expect("the test root is writable");
    let (asks, asked) = mpsc::channel();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().filter_map(Result::ok) {
            let Ok(bytes) = frame::read_frame(&mut stream, frame::LARGEST_MESSAGE) else {
                continue;
            };
            let answer = match Request::decode(bytes.as_slice()).unwrap().payload {
                Some(Payload::SplitPane(split)) => {
                    let _ = asks.send(split);
                    let reason = "this window makes no pane".to_string();
                    response::Payload::Failure(Failure { reason, ..Failure::default() })
                }
                _ => response::Payload::Window(window.clone()),
            };
            let answer = Response { payload: Some(answer) };
            let _ = frame::write_frame(&mut stream, &answer.encode_to_vec());
        }
    });
    asked
}

fn errors(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim_end().to_string()
}

#[track_caller]
fn ok(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(0), "{}", errors(output));
    String::from_utf8_lossy(&output.stdout).trim_end().to_string()
}

#[test]
fn a_file_for_a_new_pane_is_named_by_the_daemon_of_the_window_that_makes_it() {
    let two = Two::new();
    let new = ["pane", "new", "--type", "test.row", "text=a", "root=/srv/repo"];
    let said = errors(&two.zeno(&new));
    let asked = two.asked.try_recv().unwrap_or_else(|_| panic!("no pane was asked for: {said}"));
    let given: Value = serde_json::from_str(&asked.args_json).unwrap();
    let held = two.made(&["--type", "test.row", "text=a", "root=/srv/repo"]);
    // The type declares no field, so the daemon knows of this one once the pane's code has set it.
    let held = zeno_harness::until_some("the pane to hold its root", || {
        let got = command(&two.other).args(["pane", "get", &held, "root"]).output().unwrap();
        got.status.success().then(|| ok(&got))
    });
    let held: Value = serde_json::from_str(&held).unwrap();
    assert_eq!(given["root"]["path"], "/srv/repo");
    assert_eq!(given["root"]["daemon"], held["daemon"]);
}

/// Such an app skips the type, which it does not know of, and makes a shell.
#[test]
fn an_app_from_before_pane_types_is_not_asked_for_a_pane_of_one() {
    let two = Two::new();
    let old = two.other.root().join("old.sock");
    let asked = answering(&old, attached_to(two.other.socket_path()));
    let zeno = |arguments: &[&str]| {
        let mut command = command(&two.own);
        command.arg("--socket").arg(&old).args(arguments).output().unwrap()
    };
    let ran = zeno(&["pane", "new", "--type", "test.row", "text=a"]);
    let reached = asked.try_recv();
    assert!(reached.is_err(), "the app was asked for {reached:?}");
    assert_eq!(ran.status.code(), Some(1), "{}", errors(&ran));
    let said = errors(&ran);
    for part in [&*old.display().to_string(), "nothing was made", "zeno upgrade"] {
        assert!(said.contains(part), "{part}: {said}");
    }

    zeno(&["pane", "new"]);
    assert!(asked.try_recv().is_ok(), "a shell is for any app to make");
}

#[test]
fn a_type_that_cannot_be_looked_up_makes_no_pane() {
    let two = Two::new();
    let ran = two.zeno(&["pane", "new", "--type", "test.gone", "root=/srv/repo"]);
    assert_eq!(ran.status.code(), Some(1));
    assert!(errors(&ran).contains("test.gone"), "{}", errors(&ran));
    assert!(two.asked.try_recv().is_err());
}

#[test]
fn a_pane_is_used_through_the_window_that_holds_it() {
    let two = Two::new();
    let counter = two.made(&["--type", "test.counter"]);
    let described = ok(&two.zeno(&["pane", "describe", &counter]));
    assert!(described.contains("test.counter"), "{described}");
    assert_eq!(ok(&two.zeno(&["pane", "call", &counter, "add", "by=2"])), "2");
    let files = ["pane", "call", &counter, "files", "files=/a"];
    let files: Value = serde_json::from_str(&ok(&two.zeno(&files))).unwrap();
    assert_eq!(files[0]["path"], json!("/a"));
    let gone = two.zeno(&["pane", "get", "nobody"]);
    assert!(errors(&gone).contains("no pane nobody is open"), "{}", errors(&gone));
}

/// The home whose windows [`command`] finds by itself.
fn state_of(daemon: &Daemon) -> PathBuf {
    let state = daemon.root().join("no-window-here/state");
    std::fs::create_dir_all(&state).unwrap();
    state
}

#[test]
fn a_window_of_another_daemon_is_passed_over_for_the_daemon_named() {
    let two = Two::new();
    let asked = window_at(&state_of(&two.own).join("command-1.sock"), two.other.socket_path());
    let made = ok(&command(&two.own).args(["pane", "new", "--json"]).output().unwrap());
    let made: Value = serde_json::from_str(&made).unwrap();
    assert!(asked.try_recv().is_err(), "the window of the other daemon was asked");
    let pane = made["pane"].as_str().unwrap();
    assert!(
        zeno_harness::requests::snapshot(&mut two.own.connect())
            .panes
            .iter()
            .any(|held| held.pane == pane),
        "{made}"
    );
}

#[test]
fn a_command_that_finds_no_window_says_which_daemon_it_looked_for() {
    let two = Two::new();
    let path = state_of(&two.own).join("command-1.sock");
    let _asked = window_at(&path, two.other.socket_path());
    let picture = two.own.root().join("window.png");
    let mut screenshot = command(&two.own);
    let refused =
        screenshot.args(["window", "screenshot", "--out"]).arg(&picture).output().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{}", errors(&refused));
    let said = errors(&refused);
    assert!(said.contains(&two.own.socket_path().display().to_string()), "{said}");
    assert!(said.contains(&path.display().to_string()), "{said}");
}

#[test]
fn a_window_named_by_the_environment_of_another_daemon_is_refused() {
    let two = Two::new();
    let commands: [&[&str]; 12] = [
        &["pane", "new"],
        &["pane", "new", "--type", "test.row", "text=a", "root=/srv/repo"],
        &["pane", "get", "otter"],
        &["window"],
        &["window", "new"],
        &["window", "close"],
        &["window", "focus", "window-1"],
        &["tab", "focus", "t1w3r07bsd"],
        &["action", "run", "files.open"],
        &["schedule", "list"],
        &["plugin", "list"],
        &["plugin", "show", "compaction", "--daemon", "local"],
    ];
    for words in commands {
        let mut ran = command(&two.own);
        let ran = ran.env("ZENO_SOCKET", &two.window).args(words).output().unwrap();
        let said = errors(&ran);
        assert_eq!(ran.status.code(), Some(1), "{words:?}: {said}");
        assert!(said.contains(&two.window), "{words:?}: {said}");
        let daemon = two.own.socket_path().display().to_string();
        assert!(said.contains(&daemon), "{words:?}: {said}");
    }
    assert!(two.asked.try_recv().is_err());
}

/// The window is on another machine, which knows this daemon by the near end of its ssh forward.
#[test]
fn a_command_that_asks_no_zeno_runs_whichever_ones_are_named() {
    let two = Two::new();
    let plugin = two.own.root().join("plain");
    std::fs::create_dir_all(&plugin).unwrap();
    let manifest = "name = \"plain\"\nversion = \"1.0.0\"\napi = \"0.14\"\n";
    std::fs::write(plugin.join("plugin.toml"), manifest).unwrap();
    std::fs::write(plugin.join("init.lua"), "").unwrap();
    let mut check = command(&two.own);
    let check = check.env("ZENO_SOCKET", &two.window).args(["plugin", "check"]).arg(&plugin);
    ok(&check.output().unwrap());
}

#[test]
fn a_window_forwarded_to_the_daemons_machine_is_one_of_its_own() {
    let two = Two::new();
    let beside = two.own.socket_path().with_file_name("window-daemon-1.sock");
    let asked = window_at(&beside, Path::new("/laptop/forwarded.sock"));
    let mut new = command(&two.own);
    let ran = new.env("ZENO_SOCKET", &beside).args(["pane", "new"]).output().unwrap();
    assert!(asked.try_recv().is_ok(), "{}", errors(&ran));
}

/// A newer daemon takes the panes over at the same socket, and a relaunched app listens beside the
/// socket that its panes were told of.
#[test]
fn a_pane_finds_its_window_after_a_handoff_and_a_relaunch() {
    let mut two = Two::new();
    let state = state_of(&two.own);
    let quit = state.join("command-1.sock");
    let asked = window_at(&state.join("command-2.sock"), two.own.socket_path());
    two.own.replace(None);
    let mut new = command(&two.own);
    let ran = new.env("ZENO_SOCKET", &quit).args(["pane", "new"]).output().unwrap();
    assert!(asked.try_recv().is_ok(), "{}", errors(&ran));
}

#[test]
fn a_window_forwarded_for_another_install_is_not_one_of_this_daemons() {
    let two = Two::new();
    let beside = two.own.socket_path().with_file_name("window-other-1.sock");
    let asked = window_at(&beside, Path::new("/laptop/forwarded.sock"));
    let mut new = command(&two.own);
    let ran = new.env("ZENO_SOCKET", &beside).args(["pane", "new"]).output().unwrap();
    assert_eq!(ran.status.code(), Some(1), "{}", errors(&ran));
    assert!(asked.try_recv().is_err());
}

#[test]
fn a_forwarded_window_named_alone_is_about_the_daemon_it_is_forwarded_to() {
    let two = Two::new();
    let counter = two.made(&["--type", "test.counter"]);
    let beside = two.other.socket_path().with_file_name("window-daemon-1.sock");
    let _asked = window_at(&beside, Path::new("/laptop/daemon.sock"));
    let mut call = command(&two.own);
    call.env_remove("ZENO_DAEMON_SOCKET").arg("--socket").arg(&beside);
    assert_eq!(ok(&call.args(["pane", "call", &counter, "add", "by=2"]).output().unwrap()), "2");
}

#[test]
fn with_two_windows_and_no_daemon_named_a_typed_pane_asks_which_window() {
    let two = Two::new();
    let state = state_of(&two.own);
    let paths = ["command-1.sock", "command-2.sock"].map(|name| state.join(name));
    let _one = window_at(&paths[0], two.own.socket_path());
    let _two = window_at(&paths[1], two.other.socket_path());
    let mut new = command(&two.own);
    let new = new.env_remove("ZENO_DAEMON_SOCKET");
    let ran = new.args(["pane", "new", "--type", "test.row", "text=a"]).output().unwrap();
    let said = errors(&ran);
    for path in paths {
        assert!(said.contains(&path.display().to_string()), "{said}");
    }
}

#[test]
fn a_schedule_is_not_read_from_another_zeno_when_the_named_one_is_gone() {
    let two = Two::new();
    let gone = two.own.root().join("gone.sock");
    let mut list = command(&two.own);
    let ran = list.arg("--socket").arg(&gone).args(["schedule", "list"]).output().unwrap();
    assert_eq!(ran.status.code(), Some(3), "{}", errors(&ran));
    assert!(errors(&ran).contains(&gone.display().to_string()), "{}", errors(&ran));
}
