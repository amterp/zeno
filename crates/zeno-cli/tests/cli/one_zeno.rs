//! `--socket` names a window, and everything a command then asks is asked of that window's Zeno,
//! though the pane it runs in belongs to another.

use std::os::unix::net::UnixListener;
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
        let (window, asked) = window_over(&other);
        Two { own, other, window, asked }
    }

    /// Runs `zeno` in a pane of the own Zeno, naming the other's window.
    fn zeno(&self, arguments: &[&str]) -> Output {
        self.command(&self.own).args(["--socket", &self.window]).args(arguments).output().unwrap()
    }

    fn command(&self, daemon: &Daemon) -> Command {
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

    /// Makes a pane on the other daemon and returns its id.
    fn made(&self, arguments: &[&str]) -> String {
        let new = ["pane", "new", "--no-window", "--json"];
        let ran = self.command(&self.other).args(new).args(arguments).output().unwrap();
        let made: Value = serde_json::from_str(&ok(&ran)).unwrap();
        made["pane"].as_str().unwrap_or_else(|| panic!("{made}")).to_string()
    }
}

fn window_over(daemon: &Daemon) -> (String, Receiver<SplitPane>) {
    let path = daemon.root().join("app.sock");
    let listener = UnixListener::bind(&path).expect("the test root is writable");
    let window = Window {
        name: "window-1".to_string(),
        install: zeno_daemon_proto::install::INSTALL.to_string(),
        daemons: vec![Machine {
            socket: daemon.socket_path().display().to_string(),
            daemon_id: "local".to_string(),
            ..Machine::default()
        }],
        ..Window::default()
    };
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
    (path.display().to_string(), asked)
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
    let held = ok(&two.command(&two.other).args(["pane", "get", &held, "root"]).output().unwrap());
    let held: Value = serde_json::from_str(&held).unwrap();
    assert_eq!(given["root"]["path"], "/srv/repo");
    assert_eq!(given["root"]["daemon"], held["daemon"]);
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
