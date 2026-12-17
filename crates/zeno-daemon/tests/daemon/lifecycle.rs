//! Starting, stopping, and being the one daemon on a socket.

use crate::support::*;
use proto::session_request;
use zeno_harness::FIRST_ANSWER_BUDGET;

/// Take the fastest of several starts because macOS can pause a newly built binary on its first run.
#[test]
#[ignore = "./dev --perf checks the wall-clock budget on a quiet machine"]
fn a_spawned_daemon_answers_its_first_request_within_budget() {
    let starts: Vec<_> = (0..5).map(|_| daemon().started_in()).collect();
    let fastest = starts.iter().min().unwrap();
    println!("Daemon first answer: fastest {fastest:?}, all starts {starts:?}");
    assert!(
        *fastest <= FIRST_ANSWER_BUDGET,
        "daemon startup exceeded {FIRST_ANSWER_BUDGET:?} on all five starts.\n  \
         Check what the daemon does before it accepts and answers requests."
    );
}

#[test]
fn a_second_daemon_on_a_claimed_socket_leaves_the_first_serving() {
    let daemon = daemon();
    let mut second = daemon.spawn_another();
    let status = second.wait().unwrap();
    assert_eq!(status.code(), Some(3), "a second daemon exits 3, meaning another is serving");
    daemon.connect();
}

#[test]
fn startup_removes_only_stale_window_sockets_for_its_daemon() {
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;

    let live = std::cell::RefCell::new(None);
    let daemon = Daemon::start_with_home(&|home| {
        let beside = home.parent().unwrap();
        drop(UnixListener::bind(beside.join("window-daemon-wgone.sock")).unwrap());
        drop(UnixListener::bind(beside.join("window-other-wgone.sock")).unwrap());
        drop(UnixListener::bind(beside.join("window-daemon-other-wgone.sock")).unwrap());
        std::fs::write(beside.join("window-daemon-wnotes.sock"), "notes").unwrap();
        symlink("window-other-wgone.sock", beside.join("window-daemon-wlink.sock")).unwrap();
        live.replace(Some(UnixListener::bind(beside.join("window-daemon-wlive.sock")).unwrap()));
    });
    assert!(live.borrow().is_some());
    let beside = daemon.root();
    assert!(!beside.join("window-daemon-wgone.sock").exists(), "stale window socket survived");
    for kept in [
        "window-other-wgone.sock",
        "window-daemon-other-wgone.sock",
        "window-daemon-wnotes.sock",
        "window-daemon-wlink.sock",
        "window-daemon-wlive.sock",
    ] {
        assert!(beside.join(kept).exists(), "removed {kept}");
    }
}

/// Saying it is stopping before the first close, so a client can tell those closes from a tab
/// or pane somebody closed: what it closes now it has written down to bring back.
#[test]
fn stop_says_so_closes_every_pane_answers_and_exits() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    expect(&mut control, subscribe_request(), proto::Outcome::Done);
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));

    let asked = expect(
        &mut control,
        session(session_request::Request::Stop(session_request::Stop {})),
        proto::Outcome::Done,
    );
    assert_eq!(
        names(&asked.events),
        ["stopping", "tab_closed:t1", "pane_closed:p1", "pane_closed:p2"]
    );
    assert!(daemon.wait_for_exit().success());
    assert!(!daemon.socket_path().exists(), "the daemon removes its socket on the way out");
}

/// A stopping daemon answers until it exits, with every pane closed and written down for its next
/// run, so a client that subscribed then would be told they have all gone.
#[test]
fn a_stopping_daemon_takes_no_subscription() {
    let hold = std::env::temp_dir().join(format!("zeno-stop-hold-{}", std::process::id()));
    std::fs::write(&hold, "").unwrap();
    let mut daemon = daemon_with(&[("ZENO_DAEMON_STOP_HOLD", hold.to_str().unwrap())]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let stop = session(session_request::Request::Stop(session_request::Stop {}));
    expect(&mut control, stop, proto::Outcome::Done);

    let refused =
        expect(&mut daemon.connect(), subscribe_request(), proto::Outcome::Refused).answer;
    assert_eq!(refused.reason, "the daemon is stopping");
    let mut api = daemon.api();

    std::fs::remove_file(&hold).unwrap();
    let (ended, _) = api.ended();
    assert_eq!(ended.reason(), zeno_api::ended::Reason::Stopping);
    assert!(daemon.wait_for_exit().success());
}

#[test]
fn sigterm_stops_the_daemon_the_same_way() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    // SAFETY: kill signals the harness's own child.
    unsafe {
        libc::kill(daemon.pid().cast_signed(), libc::SIGTERM);
    }
    assert!(daemon.wait_for_exit().success());
    assert!(!daemon.socket_path().exists());
}

#[test]
fn sighup_does_not_stop_the_daemon() {
    let daemon = daemon();
    // SAFETY: kill signals the harness's own child.
    unsafe {
        libc::kill(daemon.pid().cast_signed(), libc::SIGHUP);
    }
    let mut control = daemon.connect();
    snapshot(&mut control);
}

#[test]
fn a_socket_path_naming_a_file_is_refused_rather_than_deleted() {
    let daemon = daemon();
    let mistyped = daemon.root().join("notes.txt");
    std::fs::write(&mistyped, "somebody's notes\n").unwrap();
    let mut refused = std::process::Command::new(env!("CARGO_BIN_EXE_zeno-daemon"))
        .arg("--socket")
        .arg(&mistyped)
        .arg("--data")
        .arg(daemon_data())
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut status = None;
    let exited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        until(
            "a daemon given a regular file as its socket to exit",
            || {
                status = refused.try_wait().unwrap();
                status.is_some()
            },
            (),
        );
    }));
    if exited.is_err() {
        let _ = refused.kill();
        let _ = refused.wait();
    }
    assert_eq!(
        std::fs::read_to_string(&mistyped).ok().as_deref(),
        Some("somebody's notes\n"),
        "the file at the socket path was replaced"
    );
    assert!(
        !status.expect("the daemon exited").success(),
        "a daemon took a regular file as its socket"
    );
    let mut said = String::new();
    std::io::Read::read_to_string(&mut refused.stderr.take().unwrap(), &mut said).unwrap();
    assert!(said.contains("not a socket"), "{said}");
}

/// A pane whose program ignores the hang-up, and its pid once the program has said it.
fn deaf_pane(control: &mut Control) -> String {
    let command = "echo pid=$$.; trap '' HUP; while :; do sleep 1; done";
    let create = proto::pane_request::Create {
        command: Some(command.to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(control, create);
    let text = until_text(control, "p1", "pid=");
    let at = text.rfind("pid=").unwrap() + 4;
    text[at..].split('.').next().unwrap().to_string()
}

fn gone_within(pid: &str, within: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + within;
    while std::time::Instant::now() < deadline {
        if process_state(pid).is_empty() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // So a failed run leaves nothing behind.
    let _ = std::process::Command::new("kill").args(["-9", pid]).status();
    false
}

/// A program that ignores SIGHUP would otherwise outlive the pane that ran it, holding whatever
/// it held, for as long as the machine runs.
#[test]
fn a_program_that_ignores_the_hang_up_is_killed_when_its_pane_closes() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let pid = deaf_pane(&mut control);
    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    assert!(gone_within(&pid, zeno_harness::PATIENCE), "pid {pid} outlived its pane");
}

/// The daemon stays until what it hung up is gone or killed, since nothing would kill it after.
#[test]
fn a_daemon_that_stops_kills_what_ignores_the_hang_up_before_it_exits() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    let pid = deaf_pane(&mut control);
    expect(
        &mut control,
        session(session_request::Request::Stop(session_request::Stop {})),
        proto::Outcome::Done,
    );
    daemon.wait_for_exit();
    assert!(
        gone_within(&pid, std::time::Duration::from_millis(500)),
        "pid {pid} outlived the daemon"
    );
}

/// A daemon named a process to end with stops once that process exits, closing its panes as a
/// stop does: what a test harness relies on when the test that started it is killed.
#[test]
fn a_daemon_told_to_end_with_a_process_stops_when_it_exits() {
    let mut owner = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = owner.id().to_string();
    let mut daemon = daemon_with(&[("ZENO_DAEMON_ENDS_WITH", &pid)]);
    let mut control = daemon.connect();
    let pane = deaf_pane(&mut control);

    owner.kill().unwrap();
    owner.wait().unwrap();

    daemon.wait_for_exit();
    assert!(!daemon.socket_path().exists(), "the stopped daemon left its socket behind");
    assert!(gone_within(&pane, std::time::Duration::from_millis(500)), "pid {pane} outlived it");
}

fn log_of(daemon: &Daemon) -> String {
    written(&daemon.root().join("daemon.log"))
}

/// A daemon killed outright writes nothing on the way out, so the next one says for it that it
/// ended that way, and when its log went quiet.
#[test]
fn a_daemon_started_after_one_was_killed_says_the_last_run_did_not_stop() {
    let mut daemon = daemon();
    assert!(!log_of(&daemon).contains("daemon.previous.unclean"), "nothing ran before this one");
    daemon.kill();
    daemon.restart();

    let log = until_some("the new daemon to say how the last one ended", || {
        Some(log_of(&daemon)).filter(|log| log.contains("daemon.previous.unclean"))
    });
    let said = log.lines().find(|line| line.contains("daemon.previous.unclean")).unwrap();
    assert!(said.contains("\"last_record_at\":\"20"), "{said}");
}

#[test]
fn a_daemon_started_after_one_stopped_says_nothing_of_the_last_run() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::Stop(session_request::Stop {})),
        proto::Outcome::Done,
    );
    daemon.wait_for_exit();
    daemon.restart();

    let log = until_some("the new daemon to say it started", || {
        Some(log_of(&daemon)).filter(|log| log.matches("daemon.started").count() == 2)
    });
    assert!(log.contains("daemon.stopped"), "{log}");
    // Written before a daemon serves, so it would be there by now.
    assert!(!log.contains("daemon.previous.unclean"), "{log}");
}

/// `ZENO_LOG_LEVEL=warn` keeps info records out of the log, and a run's start and stop are
/// info. They are written all the same, since the next daemon reads them to tell a stop from a
/// kill.
#[test]
fn a_log_that_keeps_only_warnings_still_tells_a_stop_from_a_kill() {
    let mut daemon = daemon_with(&[("ZENO_LOG_LEVEL", "warn")]);
    let mut control = daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::Stop(session_request::Stop {})),
        proto::Outcome::Done,
    );
    daemon.wait_for_exit();
    daemon.restart();
    let log = until_some("the second daemon to say it started", || {
        Some(log_of(&daemon)).filter(|log| log.matches("daemon.started").count() == 2)
    });
    assert!(!log.contains("daemon.previous.unclean"), "{log}");

    daemon.kill();
    daemon.restart();
    until_some("the third daemon to say the second did not stop", || {
        Some(log_of(&daemon)).filter(|log| log.contains("daemon.previous.unclean"))
    });
}

/// A socket this test process holds without close-on-exec when a daemon starts, as another
/// test's can be for a moment on macOS, is not kept open inside that daemon.
#[test]
fn a_daemon_holds_none_of_the_test_processes_descriptors() {
    use std::io::Read;
    use std::os::fd::AsRawFd;

    let (leaked, peer) = std::os::unix::net::UnixStream::pair().expect("a socket pair");
    // SAFETY: fcntl on a descriptor this test holds open.
    let cleared = unsafe { libc::fcntl(leaked.as_raw_fd(), libc::F_SETFD, 0) };
    assert_ne!(cleared, -1, "close-on-exec could not be cleared");
    // Before the drop: macOS refuses a timeout on a socket whose other end has closed.
    peer.set_read_timeout(Some(zeno_harness::PATIENCE)).expect("a read timeout");
    let daemon = daemon();

    drop(leaked);
    let read = (&peer).read(&mut [0; 1]);
    assert!(
        matches!(read, Ok(0)),
        "the peer should see its end closed, but read {read:?}: the daemon kept a copy"
    );
    drop(daemon);
}
