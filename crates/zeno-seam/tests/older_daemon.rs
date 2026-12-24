//! A daemon an older Zeno left running is handed to this build's daemon, agents and all.
//!
//! A newer app used to adopt it as it was, so a daemon fix reached a machine only when that
//! daemon restarted, which ends every agent in it (MIP-3, section 10; Fencil: daemon-live-handoff).
//! The older daemon here is
//! today's saying an older version (`ZENO_DAEMON_VERSION_SAID`, read only by a debug build),
//! found where this install's daemon listens, which is the only socket Zeno hands over.
//!
//! Its own binary because it points `ZENO_HOME` at a scratch home before anything reads it, so
//! the socket Zeno manages is these tests' rather than the developer's. The tests take the
//! session's turn before touching that socket, so they share it one at a time.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use prost::Message;
use zeno::proto::{
    Event, OpenWindow, ProblemsChanged, ReadWindow, Request, Response, Startup, event, request,
    response,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto::install;
use zeno_harness::requests::{create, in_new_tab, make, snapshot};
use zeno_harness::{Daemon, built_daemon, daemon_data, daemon_in_app, until, until_some};

#[test]
fn an_older_daemon_left_running_is_handed_to_this_builds() {
    let home = scratch_home();
    let mut daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_VERSION_SAID", "0.0.1")]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let before = daemon.connect().welcome().instance;
    let relay = daemon.saying_protocol_minor(19);

    let _turn = zeno::testing::fresh_session();
    left_running(home, relay.socket_path());
    open_a_window(None);

    let after = until_some("the older daemon to hand its panes to this build's", || {
        let welcome = daemon.connect().welcome().clone();
        (welcome.instance != before).then_some(welcome)
    });
    daemon.served_by(after.pid.cast_signed());
    let panes: Vec<String> =
        snapshot(&mut daemon.connect()).panes.into_iter().map(|pane| pane.pane).collect();
    assert_eq!(panes, ["p1"], "the pane did not come through the handoff");
    until("the window to follow the successor's pane", || window_panes() == ["p1"], ());
}

/// An older daemon the window follows while it hands over is sent none of this build's settings
/// or detection manifests: it would read them with its own code, and hand over a moment later.
#[test]
fn an_older_daemon_is_not_configured_on_its_way_out() {
    let home = scratch_home();
    let mut daemon = Daemon::start_with(built_daemon(), &[("ZENO_DAEMON_VERSION_SAID", "0.0.1")]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let before = daemon.connect().welcome().instance;
    let log = home.join("on-its-way-out.jsonl");
    let _ = std::fs::remove_file(&log);

    let _turn = zeno::testing::fresh_session();
    left_running(home, daemon.socket_path());
    open_a_window_with(&built_daemon(), None, &log);

    let after = until_some("the older daemon to hand its panes to this build's", || {
        let welcome = daemon.connect().welcome().clone();
        (welcome.instance != before).then_some(welcome)
    });
    daemon.served_by(after.pid.cast_signed());
    until("the window to follow the successor's pane", || window_panes() == ["p1"], ());
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(logged.contains("daemon.configuration_held"), "the older daemon was configured");
    assert!(!logged.contains("daemon.configuration_released"), "it was configured after all");
}

#[test]
fn a_named_daemon_that_does_not_report_pane_kinds_cannot_attach() {
    scratch_home();
    let daemon = Daemon::start_built();
    make(&mut daemon.connect(), create("older-terminal", in_new_tab("t")));
    let relay = daemon.saying_protocol_minor(19);

    let _turn = zeno::testing::fresh_session();
    *PROBLEMS.lock().expect("a panicking test poisoned the problems") = None;
    zeno::ffi::zeno_set_event_callback(Some(note));
    open_a_window(Some(&relay.zeno_config()));
    let upgrade = until_some("the window to ask for a daemon upgrade", || {
        problems().into_iter().map(|(_, detail)| detail).find(|detail| detail.contains("1.19"))
    });
    assert!(upgrade.contains("1.20"), "{upgrade}");
    assert!(upgrade.contains("Update Zeno"), "{upgrade}");
    assert!(window_panes().is_empty());
    assert_eq!(snapshot(&mut daemon.connect()).panes.len(), 1);
}

#[test]
fn a_refusal_is_said_once_and_the_older_daemon_goes_on() {
    let home = scratch_home();
    let daemon = Daemon::start_with(
        built_daemon(),
        &[("ZENO_DAEMON_VERSION_SAID", "0.0.1"), ("ZENO_DAEMON_HANDOFF_FAULT", "refuse")],
    );
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let before = daemon.connect().welcome().instance;

    let log = home.join("refused.jsonl");
    let _ = std::fs::remove_file(&log);
    let _turn = zeno::testing::fresh_session();
    *PROBLEMS.lock().expect("a panicking test poisoned the problems") = None;
    zeno::ffi::zeno_set_event_callback(Some(note));
    left_running(home, daemon.socket_path());
    open_a_window_with(&built_daemon(), None, &log);

    until(
        "the window to say the older daemon kept its panes",
        || problems().iter().any(|(key, _)| key == "handover:local"),
        || format!("the problems raised are {:?}", problems()),
    );
    let said: Vec<String> = problems()
        .into_iter()
        .filter(|(key, _)| key == "handover:local")
        .map(|(_, detail)| detail)
        .collect();
    assert_eq!(said.len(), 1, "the refusal was said more than once: {said:?}");
    assert!(said[0].contains("nothing in them is lost"), "the refusal said {said:?}");
    assert_eq!(daemon.connect().welcome().instance, before, "a refused handoff changed daemons");
    until(
        "the window to configure the daemon that kept its panes",
        || std::fs::read_to_string(&log).is_ok_and(|text| text.contains("configuration_released")),
        (),
    );
}

/// macOS may refuse panes whose daemon's app is gone, and a daemon taking over serves as its own app,
/// so even one of this version is worth replacing. Once: the app of the one that took over is
/// gone here too, and replacing it at every attach would never end.
#[cfg(target_os = "macos")]
#[test]
fn a_daemon_of_this_version_whose_app_is_gone_is_handed_over_once() {
    let home = scratch_home();
    let [first, second, third] =
        ["First", "Second", "Third"].map(|name| home.join(format!("{name}.app")));
    let mut daemon = Daemon::start_as_own_app(daemon_in_app(built_daemon(), &first), &[]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let before = daemon.connect().welcome().instance;
    std::fs::remove_dir_all(&first).unwrap();
    // The log rather than the problems a window is told of, since a handoff's thread outlives the
    // session that asked for it: it can raise or clear a problem while the next one opens, and
    // another test's can log here.
    let log = home.join("app-gone.jsonl");
    let logged = |event: &str, about: &str| {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        text.lines().find(|line| line.contains(event) && line.contains(about)).map(str::to_string)
    };
    let from_this_version = format!(r#""from":"{}""#, env!("CARGO_PKG_VERSION"));

    let turn = zeno::testing::fresh_session();
    left_running(home, daemon.socket_path());
    open_a_window_with(&daemon_in_app(built_daemon(), &second), None, &log);

    until_some("the daemon to hand its panes to this build's", || {
        logged("daemon.handed_over", &from_this_version)
    });
    let after = daemon.connect().welcome().clone();
    assert_ne!(after.instance, before);
    daemon.served_by(after.pid.cast_signed());
    until("the window to follow the successor's pane", || window_panes() == ["p1"], ());
    assert_eq!(logged("daemon.app_gone", "Second.app"), None);
    drop(turn);
    std::fs::remove_dir_all(&second).unwrap();

    let _turn = zeno::testing::fresh_session();
    // Another test may have had the turn since, and left its own daemon there.
    left_running(home, daemon.socket_path());
    open_a_window_with(&daemon_in_app(built_daemon(), &third), None, &log);

    until("the window to follow the daemon again", || window_panes() == ["p1"], ());
    until_some("the window to say the daemon's app is gone", || {
        logged("problem.raised", "Second.app")
    });
    assert_eq!(daemon.connect().welcome().instance, after.instance, "it was asked again");
}

/// What upgrading again after a rollback finds: the daemon stayed at the version now installed again,
/// and serves from the copy of the app that was moved away.
#[cfg(target_os = "macos")]
#[test]
fn a_daemon_of_this_version_from_another_app_is_kept_with_its_panes() {
    let home = scratch_home();
    let [moved_away, installed] =
        ["MovedAway", "Installed"].map(|name| home.join(format!("{name}.app")));
    let mut daemon = Daemon::start_as_own_app(daemon_in_app(built_daemon(), &moved_away), &[]);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    let before = daemon.connect().welcome().instance;

    let _turn = zeno::testing::fresh_session();
    left_running(home, daemon.socket_path());
    open_a_window_with(&daemon_in_app(built_daemon(), &installed), None, Path::new(""));

    until("the window to show the daemon's pane", || window_panes() == ["p1"], ());
    assert_eq!(daemon.connect().welcome().instance, before, "the daemon was replaced");
}

/// The warning is about the daemon serving, so it goes when another takes over, whoever asked for
/// that. Zeno never asks a newer daemon, so here somebody else does.
#[cfg(target_os = "macos")]
#[test]
fn the_warning_about_a_gone_app_goes_once_another_daemon_takes_over() {
    let home = scratch_home();
    let [first, carried, next] =
        ["Newer", "Carried", "Next"].map(|name| home.join(format!("{name}.app")));
    let mut daemon = Daemon::start_as_own_app(
        daemon_in_app(built_daemon(), &first),
        &[("ZENO_DAEMON_VERSION_SAID", "999.0.0")],
    );
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    std::fs::remove_dir_all(&first).unwrap();
    let warned = || problems().iter().any(|(key, said)| key == GONE && said.contains("Newer.app"));

    let _turn = zeno::testing::fresh_session();
    zeno::ffi::zeno_set_event_callback(Some(note));
    left_running(home, daemon.socket_path());
    open_a_window_with(&daemon_in_app(built_daemon(), &carried), None, Path::new(""));
    until("the window to say the daemon's app is gone", warned, || format!("{:?}", problems()));

    let answer = daemon.replace(Some(&daemon_in_app(built_daemon(), &next)));
    assert_eq!(answer.outcome(), zeno_daemon_proto::Outcome::Done, "{}", answer.reason);

    until(
        "the warning to go",
        || !problems().iter().any(|(key, _)| key == GONE),
        || format!("{:?}", problems()),
    );
}

#[cfg(target_os = "macos")]
const GONE: &str = "daemon.app-gone";

/// A home these tests own, so nothing here can resolve to a real one, pointed at once for the
/// whole binary.
fn scratch_home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let path = PathBuf::from(format!("/tmp/zeno-test/older-daemon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the harness root should be writable");
        // SAFETY: the first thing every test here does, so no thread of this binary has read the
        // environment yet; a test arriving meanwhile waits in `get_or_init`. The seam reads it on
        // the first request rather than at load.
        unsafe {
            std::env::set_var("ZENO_HOME", &path);
        }
        path
    })
}

/// Leaves `daemon` where this install's daemon listens, which is where Zeno looks for one
/// left running. Replaces whatever the last test left there.
fn left_running(home: &Path, daemon: &Path) {
    let managed = install::socket_path(home);
    std::fs::create_dir_all(managed.parent().expect("the socket is in a directory"))
        .expect("the scratch home is writable");
    let _ = std::fs::remove_file(&managed);
    std::os::unix::fs::symlink(daemon, &managed).expect("the socket can be linked");
}

fn open_a_window(config: Option<&Path>) {
    open_a_window_with(&built_daemon(), config, Path::new(""));
}

fn open_a_window_with(daemon: &Path, config: Option<&Path>, log: &Path) {
    assert_ok(&answer(request::Payload::Startup(Startup {
        config_path: config.map_or_else(String::new, |path| path.display().to_string()),
        daemon_path: daemon.to_string_lossy().into_owned(),
        log_path: log.to_string_lossy().into_owned(),
        daemon_data_path: daemon_data().to_string(),
        ..Startup::default()
    })));
    assert_ok(&answer(request::Payload::OpenWindow(OpenWindow::default())));
}

fn window_panes() -> Vec<String> {
    match answer(request::Payload::ReadWindow(ReadWindow::default())).payload {
        Some(response::Payload::Window(window)) => {
            window.panes.into_iter().map(|pane| pane.pane_id).collect()
        }
        other => panic!("reading the window answered {other:?}"),
    }
}

static PROBLEMS: Mutex<Option<ProblemsChanged>> = Mutex::new(None);

extern "C" fn note(bytes: *const u8, len: usize) {
    // SAFETY: the core guarantees `len` readable bytes for the duration of this call, which is
    // the contract in include/zeno.h.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    let event = Event::decode(bytes).expect("the core emits events this build can decode");
    if let Some(event::Payload::ProblemsChanged(problems)) = event.payload {
        *PROBLEMS.lock().expect("a panicking test poisoned the problems") = Some(problems);
    }
}

/// Each problem the window has raised, by key.
fn problems() -> Vec<(String, String)> {
    PROBLEMS
        .lock()
        .expect("a panicking test poisoned the problems")
        .clone()
        .map(|changed| {
            changed.problems.into_iter().map(|problem| (problem.key, problem.detail)).collect()
        })
        .unwrap_or_default()
}

fn answer(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = zeno::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}
