//! End-to-end delegated attachment token (`MUSTER_PANE_TOKEN`) tests combining `muster msg`
//! (`post`, `read`, `wait`) and `muster-daemon delegate` / `report` from detached workers.

use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use muster_daemon_proto::{self as proto, connection, session_request};
use muster_harness::requests::{beside, create, expect, in_new_tab, make, session, snapshot};
use muster_harness::{Daemon, PATIENCE, built_daemon, until_some};

fn daemon_bin() -> std::path::PathBuf {
    built_daemon()
}

fn until_reported(daemon: &Daemon, count: usize) -> Vec<String> {
    let path = daemon.root().join("home/fake-agent-reported");
    until_some(&format!("{count} fake-agent commands"), || {
        let lines: Vec<String> =
            std::fs::read_to_string(&path).ok()?.lines().map(str::to_string).collect();
        (lines.len() >= count).then_some(lines)
    })
}

fn mint_from_pane(daemon: &Daemon, pane: &str, expected_count: usize) -> String {
    let bin = daemon_bin();
    daemon.type_into(pane, &format!("hook-run {} delegate mint", bin.display()));
    let lines = until_reported(daemon, expected_count);
    assert_eq!(lines[expected_count - 1], "hook-run 0");
    let token = std::fs::read_to_string(daemon.root().join("home/fake-agent-hook-out"))
        .unwrap()
        .trim()
        .to_string();
    assert!(token.starts_with("mdt_"), "{token:?}");
    token
}

fn callsign(daemon: &Daemon, pane: &str) -> String {
    let mut control = daemon.connect();
    snapshot(&mut control)
        .panes
        .into_iter()
        .find(|record| record.pane == pane)
        .and_then(|record| record.callsign)
        .unwrap()
}

fn run_detached_msg(
    daemon: &Daemon,
    identified_as_agent: bool,
    env_pane: Option<&str>,
    token: Option<&str>,
    msg_args: &[&str],
) -> Output {
    let cli = env!("CARGO_BIN_EXE_muster");
    let mut cmd = if identified_as_agent {
        let mut c = Command::new(daemon.agent_path());
        c.args(["nested-report", "run", cli]);
        c.args(msg_args);
        c
    } else {
        let mut c = Command::new(cli);
        c.args(msg_args);
        c
    };
    cmd.env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("MUSTER_DAEMON", daemon_bin())
        .env("MUSTER_DAEMON_SOCKET", daemon.socket_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(pane) = env_pane {
        cmd.env("MUSTER_PANE", pane);
    }
    if let Some(tok) = token {
        cmd.env("MUSTER_PANE_TOKEN", tok);
    }
    cmd.process_group(0);
    cmd.output().expect("detached worker msg runs")
}

#[test]
fn detached_worker_uses_token_for_msg_post_read_and_wait_across_attachments_and_switches() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    daemon.run_agent("p1");
    daemon.run_agent("p2");

    let p1_word = callsign(&daemon, "p1");
    let p2_word = callsign(&daemon, "p2");

    let t1 = mint_from_pane(&daemon, "p1", 1);
    let t2 = mint_from_pane(&daemon, "p2", 2);

    // 1. Identified detached worker posts from p1 -> p2 using t1 (even with MUSTER_PANE=p2: token
    //    wins!).
    let post = run_detached_msg(
        &daemon,
        true,
        Some("p2"),
        Some(&t1),
        &["msg", "post", "--to", &p2_word, "hello-from-worker-1"],
    );
    assert!(post.status.success());
    assert_eq!(until_reported(&daemon, 3)[2], "nested 0");

    // 2. Unidentified detached worker reads as p2 using t2 (two attachments active at once).
    let read_p2 = run_detached_msg(&daemon, false, None, Some(&t2), &["msg", "read"]);
    assert!(read_p2.status.success(), "{}", String::from_utf8_lossy(&read_p2.stderr));
    let p2_stdout = String::from_utf8_lossy(&read_p2.stdout);
    assert!(p2_stdout.contains("hello-from-worker-1"), "{p2_stdout}");

    // 3. p2 replies to p1; identified detached worker WITHOUT a token is refused on `msg read`
    //    and `msg wait`, then WITH t1 succeeds on BOTH `msg wait` and `msg read`!
    let reply = run_detached_msg(
        &daemon,
        false,
        None,
        Some(&t2),
        &["msg", "post", "--to", &p1_word, "reply-for-p1"],
    );
    assert!(reply.status.success(), "{}", String::from_utf8_lossy(&reply.stderr));

    let denied_read = run_detached_msg(&daemon, true, Some("p1"), None, &["msg", "read"]);
    assert!(denied_read.status.success());
    assert_eq!(until_reported(&daemon, 4)[3], "nested 1", "identified worker read without token");

    let ok_wait =
        run_detached_msg(&daemon, true, Some("p1"), Some(&t1), &["msg", "wait", "--timeout", "2"]);
    assert!(ok_wait.status.success());
    assert_eq!(until_reported(&daemon, 5)[4], "nested 0", "identified worker wait with token");
    let nested_out =
        std::fs::read_to_string(daemon.root().join("home/fake-agent-nested-out")).unwrap();
    assert!(nested_out.contains("new"), "wait output did not report unread message: {nested_out}");

    let ok_read = run_detached_msg(&daemon, true, Some("p1"), Some(&t1), &["msg", "read"]);
    assert!(ok_read.status.success());
    assert_eq!(until_reported(&daemon, 6)[5], "nested 0", "identified worker read with token");
    let nested_out =
        std::fs::read_to_string(daemon.root().join("home/fake-agent-nested-out")).unwrap();
    assert!(nested_out.contains("reply-for-p1"), "{nested_out}");

    // 4. Session switch under same client pid revokes t1; delayed post/read with t1 is refused.
    let t1_next = mint_from_pane(&daemon, "p1", 7);
    let stale_post = run_detached_msg(
        &daemon,
        false,
        Some("p1"),
        Some(&t1),
        &["msg", "post", "--to", &p2_word, "stale-post"],
    );
    assert!(!stale_post.status.success(), "old token posted after session switch");
    assert!(!String::from_utf8_lossy(&stale_post.stderr).contains(&t1));

    // 5. Invalid or empty token with valid MUSTER_PANE is refused, never ignored.
    let invalid = run_detached_msg(
        &daemon,
        false,
        Some("p1"),
        Some("mdt_not_real"),
        &["msg", "post", "--to", &p2_word, "forged"],
    );
    assert!(!invalid.status.success(), "invalid token was ignored");

    let empty = run_detached_msg(
        &daemon,
        false,
        Some("p1"),
        Some(""),
        &["msg", "post", "--to", &p2_word, "empty-token"],
    );
    assert!(!empty.status.success(), "empty token fell back to MUSTER_PANE");

    // 6. Revoking p1's new attachment via foreground agent blocks delivery after detach.
    daemon.type_into("p1", &format!("hook-run {} delegate revoke", daemon_bin().display()));
    assert_eq!(until_reported(&daemon, 8)[7], "hook-run 0");
    let after_detach = run_detached_msg(
        &daemon,
        false,
        Some("p1"),
        Some(&t1_next),
        &["msg", "post", "--to", &p2_word, "after-detach"],
    );
    assert!(!after_detach.status.success(), "token worked after foreground revoke");
}

/// A token's post as the human is marked with its pane's agent. While the pane shows no agent
/// there is nothing to mark it with, so it is refused rather than left to read as the person's.
#[test]
fn a_tokens_post_as_the_human_is_refused_while_its_pane_shows_no_agent() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let token = mint_from_pane(&daemon, "p1", 1);
    let lead = |arguments: &[&str]| {
        let arguments = [&["msg", "--as", "lead"], arguments].concat();
        let ran = run_detached_msg(&daemon, false, None, None, &arguments);
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
        String::from_utf8_lossy(&ran.stdout).trim_end().to_string()
    };
    lead(&["join", "--group", "crew"]);

    // Stopped, the agent leaves the terminal to the shell that started it, and is still running.
    let agent = std::fs::read_to_string(daemon.root().join("home/fake-agent-pid")).unwrap();
    let stopped = Command::new("kill").args(["-STOP", agent.trim()]).status().unwrap();
    assert!(stopped.success());
    until_some("p1 to show no agent", || {
        let panes = snapshot(&mut control).panes;
        let p1 = panes.into_iter().find(|record| record.pane == "p1")?;
        p1.harness.is_none().then_some(())
    });

    let post = ["msg", "--as", "@human", "post", "--to", "lead", "approved"];
    let join = ["msg", "join", "--name", "@human", "--group", "crew"];
    for as_human in [&post[..], &join] {
        let asked = run_detached_msg(&daemon, false, None, Some(&token), as_human);
        let said = String::from_utf8_lossy(&asked.stderr);
        assert_eq!(asked.status.code(), Some(1), "{as_human:?}: {said}");
        assert!(said.contains("no active agent"), "{as_human:?}: {said}");
    }
    assert_eq!(lead(&["read"]), "nothing unread");
}

#[test]
fn delegated_token_ignores_leftover_messaging_wake_socket_socket() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    daemon.run_agent("p1");
    daemon.run_agent("p2");

    let p1_word = callsign(&daemon, "p1");
    let p2_word = callsign(&daemon, "p2");
    let t1 = mint_from_pane(&daemon, "p1", 1);
    let t2 = mint_from_pane(&daemon, "p2", 2);

    let other_wake_socket = daemon.root().join("other-wake_socket.sock");
    let _other_listener = UnixListener::bind(&other_wake_socket).unwrap();
    let other_join = Command::new(env!("CARGO_BIN_EXE_muster"))
        .args(["msg", "join", "--name", "other", "--group", "g-other"])
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("MUSTER_DAEMON", daemon_bin())
        .env("MUSTER_DAEMON_SOCKET", daemon.socket_path())
        .env("CLAUDE_CODE_MESSAGING_SOCKET", &other_wake_socket)
        .output()
        .unwrap();
    assert!(other_join.status.success(), "{}", String::from_utf8_lossy(&other_join.stderr));

    let delegated_with_wake_socket = Command::new(env!("CARGO_BIN_EXE_muster"))
        .args(["msg", "post", "--to", &p2_word, "from-token-not-wake_socket"])
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("MUSTER_DAEMON", daemon_bin())
        .env("MUSTER_DAEMON_SOCKET", daemon.socket_path())
        .env("MUSTER_PANE_TOKEN", &t1)
        .env("CLAUDE_CODE_MESSAGING_SOCKET", &other_wake_socket)
        .output()
        .unwrap();
    assert!(
        delegated_with_wake_socket.status.success(),
        "{}",
        String::from_utf8_lossy(&delegated_with_wake_socket.stderr)
    );

    let read_after_wake_socket =
        run_detached_msg(&daemon, false, None, Some(&t2), &["msg", "read"]);
    let read_out = String::from_utf8_lossy(&read_after_wake_socket.stdout);
    assert!(read_out.contains("from-token-not-wake_socket"), "{read_out}");
    assert!(read_out.contains(&p1_word), "expected author {p1_word}, got: {read_out}");
    assert!(
        !read_out.contains("other:"),
        "token hijacked leftover wake socket participant: {read_out}"
    );
}

#[test]
fn replacing_delegation_cancels_in_flight_msg_wait_without_consuming_next_session_message() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    daemon.run_agent("p1");
    daemon.run_agent("p2");

    let p1_word = callsign(&daemon, "p1");
    let t1 = mint_from_pane(&daemon, "p1", 1);
    let t2 = mint_from_pane(&daemon, "p2", 2);

    let mut logging = daemon.connect();
    let follow = session_request::Request::FollowLog(session_request::FollowLog { after: None });
    expect(&mut logging, session(follow), proto::Outcome::Done);

    // Start a long blocking wait holding t1.
    let cli = env!("CARGO_BIN_EXE_muster");
    let home = daemon.root().join("home");
    let socket = daemon.socket_path().to_path_buf();
    let bin = daemon_bin();
    let t1_for_wait = t1.clone();
    let waiter = std::thread::spawn(move || {
        let mut cmd = Command::new(cli);
        cmd.args(["msg", "wait", "--timeout", "15"])
            .env_clear()
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .env("MUSTER_DAEMON", bin)
            .env("MUSTER_DAEMON_SOCKET", socket)
            .env("MUSTER_PANE_TOKEN", t1_for_wait)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        cmd.output().unwrap()
    });
    logging.logged_until("msg.waiting", PATIENCE);

    // Session switch under the same client pid replaces t1 with t1_next.
    let switched = Instant::now();
    let t1_next = mint_from_pane(&daemon, "p1", 3);
    let wait_out = waiter.join().unwrap();
    assert!(
        !wait_out.status.success(),
        "in-flight wait for replaced token succeeded: {}",
        String::from_utf8_lossy(&wait_out.stdout)
    );
    assert!(
        switched.elapsed() < Duration::from_secs(5),
        "in-flight wait took too long to cancel after replacement: {:?}",
        switched.elapsed()
    );

    // A message posted after the switch must reach t1_next without having been consumed by t1.
    let posted = run_detached_msg(
        &daemon,
        false,
        None,
        Some(&t2),
        &["msg", "post", "--to", &p1_word, "for-next-session"],
    );
    assert!(posted.status.success(), "{}", String::from_utf8_lossy(&posted.stderr));

    let next_wait =
        run_detached_msg(&daemon, false, None, Some(&t1_next), &["msg", "wait", "--timeout", "2"]);
    assert!(next_wait.status.success(), "{}", String::from_utf8_lossy(&next_wait.stderr));
    let next_read = run_detached_msg(&daemon, false, None, Some(&t1_next), &["msg", "read"]);
    assert!(next_read.status.success(), "{}", String::from_utf8_lossy(&next_read.stderr));
    let next_out = String::from_utf8_lossy(&next_read.stdout);
    assert!(next_out.contains("for-next-session"), "{next_out}");
}

#[test]
fn newer_muster_msg_with_token_refuses_older_daemon_without_delegation() {
    let dir = std::env::temp_dir().join(format!("muster-cli-old-token-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("old.sock");
    let listener = UnixListener::bind(&socket).unwrap();

    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let _hello = connection::receive::<proto::Hello>(&mut stream).unwrap().unwrap();
            let welcome = proto::HelloAnswer {
                answer: Some(proto::hello_answer::Answer::Welcome(proto::Welcome {
                    protocol: Some(proto::Version { major: 1, minor: 19 }),
                    ..proto::Welcome::default()
                })),
            };
            connection::send(&mut stream, &welcome).unwrap();
            assert!(
                connection::receive::<proto::Request>(&mut stream).unwrap().is_none(),
                "CLI sent token request to 1.19 daemon"
            );
        }
    });

    for token in ["mdt_fake", ""] {
        let output = Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(["msg", "read"])
            .env_clear()
            .env("HOME", &dir)
            .env("MUSTER_HOME", &dir)
            .env("MUSTER_DAEMON_SOCKET", &socket)
            .env("MUSTER_PANE", "p1")
            .env("MUSTER_PANE_TOKEN", token)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "token {token:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("1.19"), "{stderr}");
        assert!(stderr.contains("delegated attachment token"), "{stderr}");
    }
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
