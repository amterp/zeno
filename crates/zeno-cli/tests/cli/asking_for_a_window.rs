//! `zeno window new` and `zeno window reopen`, asked of the app that is running.
//!
//! Every window of an install is a window of one process (mip/0006-one-process.md, Fencil:
//! one-process-for-all-windows), so the command
//! asks the running app for a window and waits for it to be listed. The far end here is a listener
//! standing in for that app, answering with the real schema: it opens a window when asked, and
//! lists it afterwards, which is all the command can see of an app doing so.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use prost::Message;
use zeno_proto::{
    AskForWindow, Failure, Ok as Accepted, OtherWindow, Request, Response, ViewChanged, Window,
    frame, request, response,
};

#[test]
fn a_new_window_is_asked_of_the_running_app_and_named_once_open() {
    let scratch = Scratch::new("ask-new");
    let app = App::answering(scratch.home(), 501, "window-1", "window-2");

    let (code, out, errors) = run(&["window", "new"], scratch.home(), BTreeMap::new());

    assert_eq!(code, 0, "asking the running app for a window failed: {errors}");
    assert_eq!(out.trim(), "window-2", "the command did not name the window that opened");
    let asked = app.asked();
    assert_eq!(asked.len(), 1, "the app was not asked exactly once: {asked:?}");
    assert!(asked[0].fresh, "a new window was asked for as a closed one");
    assert_eq!(asked[0].install, zeno_daemon_proto::install::INSTALL);
}

#[test]
fn a_closed_window_is_asked_for_by_name() {
    let scratch = Scratch::new("ask-named");
    let app = App::answering(scratch.home(), 502, "window-1", "window-3");

    let (code, out, errors) =
        run(&["window", "reopen", "window-3"], scratch.home(), BTreeMap::new());

    assert_eq!(code, 0, "asking for a closed window by name failed: {errors}");
    assert_eq!(out.trim(), "window-3");
    let asked = app.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(!asked[0].fresh, "a closed window was asked for as a new one");
    assert_eq!(asked[0].name, "window-3");
}

/// An app that will not open a window - another install's, or one from before windows shared a
/// process - is passed over, and the command falls back to starting the app.
#[test]
fn an_app_that_refuses_is_passed_over_for_starting_one() {
    let scratch = Scratch::new("ask-refused");
    let app = App::refusing(scratch.home(), 503, "window-1");
    let environment =
        BTreeMap::from([("ZENO_APP".to_string(), "/tmp/zeno-cli/no-such.app".to_string())]);

    let (code, _, errors) = run(&["window", "new"], scratch.home(), environment);

    assert_ne!(code, 0, "a window was reported opened though nothing could open one");
    assert!(
        errors.contains("no-such.app"),
        "the command did not go on to start the app after the running one refused: {errors}"
    );
    assert_eq!(app.asked().len(), 1, "the running app was not asked first");
}

/// A pane of a headless Zeno outlives the app. Starting the app for it would show the person a
/// window.
#[test]
fn no_app_is_started_in_a_headless_zeno_s_home() {
    let scratch = Scratch::new("ask-headless");
    std::fs::write(scratch.home().join("state/headless"), "").expect("/tmp is writable");
    let environment =
        BTreeMap::from([("ZENO_APP".to_string(), "/tmp/zeno-cli/no-such.app".to_string())]);

    let (code, _, errors) = run(&["window", "new"], scratch.home(), environment);

    assert_ne!(code, 0, "an app was started in a headless Zeno's home");
    assert!(errors.contains("--headless") && !errors.contains("no-such.app"), "{errors}");
}

/// A pane is told the socket of the app that made it and no home, and the person's own Zeno is
/// what the default home holds.
#[test]
fn a_pane_a_headless_zeno_left_behind_asks_no_other_app() {
    let headless = Scratch::new("ask-left-behind");
    std::fs::write(headless.home().join("state/headless"), "").expect("/tmp is writable");
    let person = Scratch::new("ask-person");
    let theirs = person.home().join(".zeno");
    std::fs::create_dir_all(theirs.join("state")).expect("/tmp is writable");
    let app = App::answering(&theirs, 506, "window-1", "window-2");
    let socket = headless.home().join("state/command-1.sock");
    let environment = BTreeMap::from([
        ("HOME".to_string(), person.home().to_string_lossy().into_owned()),
        ("ZENO_SOCKET".to_string(), socket.to_string_lossy().into_owned()),
        ("ZENO_APP".to_string(), "/tmp/zeno-cli/no-such.app".to_string()),
    ]);

    for argv in [["window", "new"], ["window", "reopen"]] {
        let (code, _, errors) = run_in(&argv, &environment);
        assert_ne!(code, 0, "{argv:?} opened a window");
        assert!(errors.contains("--headless"), "{argv:?}: {errors}");
    }
    assert!(app.asked().is_empty(), "the person's Zeno was asked for a window");
}

/// The person's Zeno, which the pane this runs in belongs to, and another named with `--socket`.
#[test]
fn a_socket_the_caller_names_is_the_only_app_asked() {
    let person = Scratch::new("ask-beside");
    let theirs = App::answering(person.home(), 508, "window-1", "window-2");
    let other = Scratch::new("ask-socket");
    // A checkout's app is another install's than an installed CLI.
    let named = App::of_another_install(other.home(), 509, "window-1", "window-7");
    let environment = in_a_pane_of(&person, 508);
    let socket = other.home().join("state/command-509.sock").to_string_lossy().into_owned();

    let (code, out, errors) = run_in(&["--socket", &socket, "window", "new"], &environment);
    assert_eq!((code, out.trim()), (0, "window-7"), "{errors}");
    assert_eq!(named.asked()[0].install, "another-install");
    let argv = ["--socket", &socket, "window", "reopen", "window-7"];
    let (code, out, errors) = run_in(&argv, &environment);
    assert_eq!((code, out.trim()), (0, "window-7"), "{errors}");
    assert!(theirs.asked().is_empty(), "the Zeno this pane is in was asked for a window");
}

#[test]
fn a_named_app_that_is_gone_or_refuses_opens_no_window_elsewhere() {
    let person = Scratch::new("ask-beside-gone");
    let theirs = App::answering(person.home(), 510, "window-1", "window-2");
    let other = Scratch::new("ask-gone");
    let refusing = App::refusing(other.home(), 511, "window-1");
    let environment = in_a_pane_of(&person, 510);

    for (pid, said) in [(511, "another install"), (512, "--socket said to look")] {
        let socket = other.home().join(format!("state/command-{pid}.sock"));
        let socket = socket.to_string_lossy();
        for argv in [
            &["--socket", &socket, "window", "new"][..],
            &["--socket", &socket, "window", "new", "--daemon", "local"],
            &["--socket", &socket, "window", "reopen"],
        ] {
            let (code, _, errors) = run_in(argv, &environment);
            assert_ne!(code, 0, "{argv:?}");
            assert!(errors.contains(said) && !errors.contains("no-such.app"), "{argv:?}: {errors}");
        }
    }
    assert_eq!(refusing.asked().len(), 3);
    assert!(theirs.asked().is_empty(), "the Zeno this pane is in was asked for a window");
}

/// Each of these would otherwise act on the daemon of the Zeno this runs in.
#[test]
fn a_command_no_window_carries_out_refuses_a_socket() {
    let person = Scratch::new("ask-daemon-only");
    let environment = in_a_pane_of(&person, 513);

    for argv in [
        &["msg", "read"][..],
        &["plugin", "reload", "--from-disk"],
        &["pkg", "list"],
        &["events"],
        &["forward", "list"],
        &["daemons", "reconnect", "devenv"],
        &["harness", "list"],
        &["telemetry", "summary"],
        &["lua", "--here", "-e", "return 1"],
        &["theme", "list"],
        &["config", "check"],
        &["harness", "refresh", "--all"],
    ] {
        let argv = [&["--socket", "/tmp/zeno-cli/other.sock"], argv].concat();
        let (code, _, errors) = run_in(&argv, &environment);
        assert_eq!(code, 1, "{argv:?}: {errors}");
        assert!(errors.contains("--socket cannot say which"), "{argv:?}: {errors}");
    }
    // These ask a window which daemon it is attached to.
    for argv in [&["lua", "-e", "return 1"][..], &["schedule", "list"], &["action", "run", "a.b"]] {
        let argv = [&["--socket", "/tmp/zeno-cli/other.sock"], argv].concat();
        let (code, _, errors) = run_in(&argv, &environment);
        assert_ne!(code, 0, "{argv:?}");
        assert!(errors.contains("--socket said to look"), "{argv:?}: {errors}");
    }
}

#[test]
fn a_list_of_windows_is_the_named_app_s_alone() {
    let person = Scratch::new("ask-list-beside");
    let _theirs = App::answering(person.home(), 514, "window-1", "window-2");
    let other = Scratch::new("ask-list");
    let _named = App::answering(other.home(), 515, "window-8", "window-9");
    let environment = in_a_pane_of(&person, 514);
    let socket = other.home().join("state/command-515.sock").to_string_lossy().into_owned();

    let (code, out, errors) =
        run_in(&["--socket", &socket, "--json", "window", "list"], &environment);
    assert_eq!(code, 0, "{errors}");
    let listed: serde_json::Value = serde_json::from_str(&out).unwrap();
    let windows = listed["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 1, "{out}");
    assert_eq!(
        (&windows[0]["window"], &windows[0]["socket"]),
        (&"window-8".into(), &socket.into())
    );

    let gone = ["--socket", "/tmp/zeno-cli/other.sock", "window", "list", "--closed"];
    let (code, _, errors) = run_in(&gone, &environment);
    assert_ne!(code, 0);
    assert!(errors.contains("--socket said to look"), "{errors}");
}

fn in_a_pane_of(scratch: &Scratch, pid: u32) -> BTreeMap<String, String> {
    let home = scratch.home().to_string_lossy().into_owned();
    BTreeMap::from([
        ("ZENO_SOCKET".to_string(), format!("{home}/state/command-{pid}.sock")),
        ("ZENO_HOME".to_string(), home),
        ("ZENO_APP".to_string(), "/tmp/zeno-cli/no-such.app".to_string()),
    ])
}

/// A window asked for on one machine names it to the app, which is the app that follows it.
#[test]
fn a_window_on_a_machine_is_asked_of_the_app_following_it() {
    let scratch = Scratch::new("ask-daemon");
    let app = App::answering(scratch.home(), 504, "window-1", "window-2");

    let (code, out, errors) =
        run(&["window", "new", "--daemon", "local"], scratch.home(), BTreeMap::new());

    assert_eq!(code, 0, "asking for a window on a machine the app follows failed: {errors}");
    assert_eq!(out.trim(), "window-2");
    let asked = app.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].fresh && asked[0].daemon == "local", "{asked:?}");
}

/// This install's app refusing a machine it does not follow is the answer, rather than a reason
/// to start another app, which would not follow it either.
#[test]
fn a_window_on_a_machine_the_app_refuses_is_refused() {
    let scratch = Scratch::new("ask-no-daemon");
    let app = App::answering(scratch.home(), 505, "window-1", "window-2");
    let environment =
        BTreeMap::from([("ZENO_APP".to_string(), "/tmp/zeno-cli/no-such.app".to_string())]);

    let (code, _, errors) =
        run(&["window", "new", "--daemon", "devenv"], scratch.home(), environment);

    assert_ne!(code, 0, "a window was reported opened on a machine nothing follows");
    assert!(errors.contains("devenv") && !errors.contains("no-such.app"), "{errors}");
    assert_eq!(app.asked().len(), 1, "this install's app was not asked");
}

/// An app that says it is another install's is not asked: its windows follow another daemon.
#[test]
fn an_app_of_another_install_is_not_asked() {
    let scratch = Scratch::new("ask-other-install");
    let app = App::of_another_install(scratch.home(), 506, "window-1", "window-2");
    let environment =
        BTreeMap::from([("ZENO_APP".to_string(), "/tmp/zeno-cli/no-such.app".to_string())]);

    let (code, _, errors) = run(&["window", "new"], scratch.home(), environment);

    assert_ne!(code, 0);
    assert!(errors.contains("no-such.app"), "the command did not go on to start the app: {errors}");
    assert!(app.asked().is_empty(), "another install's app was asked for a window");
}

/// A window listed in the app before its first tab has arrived is not returned until a targeted
/// read reports a tab, so an immediate follow-up command targeting that window does not race
/// `pane.create`.
#[test]
fn a_new_window_waits_for_its_first_tab_before_returning() {
    let scratch = Scratch::new("ask-wait-tab");
    let app = App::listening(
        scratch.home(),
        507,
        "window-1",
        Some("window-2".to_string()),
        zeno_daemon_proto::install::INSTALL,
        1,
    );

    let (code, out, errors) =
        run(&["window", "new", "--daemon", "local"], scratch.home(), BTreeMap::new());

    assert_eq!(code, 0, "waiting for the new window's first tab failed: {errors}");
    assert_eq!(out.trim(), "window-2");
    assert_eq!(
        app.target_reads(),
        2,
        "expected one empty-tab read followed by one ready read for window-2"
    );
}

/// What a stand-in app was asked, and whether it says yes.
struct App {
    asked: Arc<Mutex<Vec<AskForWindow>>>,
    target_reads: Arc<AtomicUsize>,
}

impl App {
    /// This install's app: opens `opens` when asked, and lists it from then on beside `name`. A
    /// machine other than `local` is refused, as the core refuses one it does not follow.
    fn answering(home: &Path, pid: u32, name: &str, opens: &str) -> App {
        App::listening(
            home,
            pid,
            name,
            Some(opens.to_string()),
            zeno_daemon_proto::install::INSTALL,
            0,
        )
    }

    /// An app too old to say its install, which refuses every request for a window.
    fn refusing(home: &Path, pid: u32, name: &str) -> App {
        App::listening(home, pid, name, None, "", 0)
    }

    fn of_another_install(home: &Path, pid: u32, name: &str, opens: &str) -> App {
        App::listening(home, pid, name, Some(opens.to_string()), "another-install", 0)
    }

    fn listening(
        home: &Path,
        pid: u32,
        name: &str,
        opens: Option<String>,
        install: &'static str,
        empty_target_reads: usize,
    ) -> App {
        let path = home.join("state").join(format!("command-{pid}.sock"));
        let listener = UnixListener::bind(&path).expect("the temporary directory is writable");
        let asked = Arc::new(Mutex::new(Vec::new()));
        let heard = Arc::clone(&asked);
        let target_reads = Arc::new(AtomicUsize::new(0));
        let seen_target_reads = Arc::clone(&target_reads);
        let name = name.to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let Ok(bytes) = frame::read_frame(&mut stream, frame::LARGEST_MESSAGE) else {
                    continue;
                };
                let request = Request::decode(bytes.as_slice()).unwrap_or_default();
                let answer = if let Some(request::Payload::AskForWindow(ask)) = request.payload {
                    let unfollowed = !ask.daemon.is_empty() && ask.daemon != "local";
                    let reason = format!("this Zeno follows no machine called {}", ask.daemon);
                    heard.lock().expect("a test thread panicked").push(ask);
                    if unfollowed {
                        response::Payload::Failure(Failure { reason, ..Failure::default() })
                    } else if opens.is_some() {
                        response::Payload::Ok(Accepted::default())
                    } else {
                        response::Payload::Failure(Failure {
                            reason: "this app belongs to another install".to_string(),
                            ..Failure::default()
                        })
                    }
                } else {
                    let opened = !heard.lock().expect("a test thread panicked").is_empty();
                    let others = opens
                        .iter()
                        .filter(|_| opened)
                        .map(|window| OtherWindow {
                            name: window.clone(),
                            pid,
                            ..OtherWindow::default()
                        })
                        .collect();
                    let targeting_opened =
                        opened && opens.as_deref() == Some(request.window.as_str());
                    let (answering, tab_id) = if targeting_opened {
                        let read = seen_target_reads.fetch_add(1, Ordering::SeqCst);
                        let tab = if read < empty_target_reads { "" } else { "t2" };
                        (request.window.clone(), tab)
                    } else {
                        (name.clone(), "t1")
                    };
                    response::Payload::Window(Window {
                        name: answering,
                        windows: others,
                        install: install.to_string(),
                        view: Some(Box::new(ViewChanged {
                            tab_id: tab_id.to_string(),
                            ..ViewChanged::default()
                        })),
                        ..Window::default()
                    })
                };
                let encoded = Response { payload: Some(answer) }.encode_to_vec();
                let _ = frame::write_frame(&mut stream, &encoded);
                let mut drained = Vec::new();
                let _ = stream.read_to_end(&mut drained);
            }
        });
        App { asked, target_reads }
    }

    fn asked(&self) -> Vec<AskForWindow> {
        self.asked.lock().expect("a test thread panicked").clone()
    }

    fn target_reads(&self) -> usize {
        self.target_reads.load(Ordering::SeqCst)
    }
}

/// A home of its own per test and per process, under `/tmp` so a socket path fits in the hundred
/// bytes it has.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(named: &str) -> Scratch {
        let root = PathBuf::from("/tmp/zeno-cli").join(format!("{}-{named}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("state")).expect("/tmp is writable");
        Scratch { root }
    }

    fn home(&self) -> &Path {
        &self.root
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn run(
    argv: &[&str],
    home: &Path,
    mut environment: BTreeMap<String, String>,
) -> (i32, String, String) {
    environment.insert("ZENO_HOME".to_string(), home.to_string_lossy().into_owned());
    run_in(argv, &environment)
}

fn run_in(argv: &[&str], environment: &BTreeMap<String, String>) -> (i32, String, String) {
    let argv: Vec<String> = argv.iter().map(|word| (*word).to_string()).collect();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let code =
        zeno_cli::run(&argv, environment, None, &mut std::io::empty(), &mut out, &mut errors);
    (
        code,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&errors).into_owned(),
    )
}
