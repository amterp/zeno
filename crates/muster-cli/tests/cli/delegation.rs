//! End-to-end delegated attachment token (`MUSTER_PANE_TOKEN`) tests combining `muster msg`
//! (`post`, `read`, `wait`) and `muster-daemon delegate` / `report` from detached workers.

use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};

use muster_daemon_proto::{self as proto, connection};
use muster_harness::requests::{beside, create, in_new_tab, make, snapshot};
use muster_harness::{Daemon, built_daemon, until_some};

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

    // 5. Invalid token with valid MUSTER_PANE is refused, never ignored.
    let invalid = run_detached_msg(
        &daemon,
        false,
        Some("p1"),
        Some("mdt_not_real"),
        &["msg", "post", "--to", &p2_word, "forged"],
    );
    assert!(!invalid.status.success(), "invalid token was ignored");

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

#[test]
fn newer_muster_msg_with_token_refuses_older_daemon_without_delegation() {
    let dir = std::env::temp_dir().join(format!("muster-cli-old-token-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("old.sock");
    let listener = UnixListener::bind(&socket).unwrap();

    let server = std::thread::spawn(move || {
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
    });

    let output = Command::new(env!("CARGO_BIN_EXE_muster"))
        .args(["msg", "read"])
        .env_clear()
        .env("HOME", &dir)
        .env("MUSTER_HOME", &dir)
        .env("MUSTER_DAEMON_SOCKET", &socket)
        .env("MUSTER_PANE", "p1")
        .env("MUSTER_PANE_TOKEN", "mdt_fake")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("1.19"), "{stderr}");
    assert!(stderr.contains("delegated attachment token"), "{stderr}");
}
