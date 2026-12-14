//! `muster lua` against a real muster-daemon, with no window anywhere: code run once from the
//! command line, a file and standard input, and a watcher loaded, listed and stopped.

use std::io::Write;
use std::process::{Command, Output, Stdio};

use muster_harness::Daemon;
use muster_harness::requests::{create, in_new_tab, make};
use serde_json::Value;

fn daemon() -> Daemon {
    Daemon::start_with_plugins(muster_harness::built_daemon(), &[])
}

fn cli(daemon: &Daemon, pane: Option<&str>, arguments: &[&str]) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_muster"));
    cli.args(arguments)
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("MUSTER_DAEMON_SOCKET", daemon.socket_path())
        .current_dir(daemon.root())
        .stdin(Stdio::null());
    if let Some(pane) = pane {
        cli.env("MUSTER_PANE", pane);
    }
    cli
}

fn muster(daemon: &Daemon, pane: Option<&str>, arguments: &[&str]) -> Output {
    cli(daemon, pane, arguments).output().expect("muster runs")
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

#[test]
fn code_runs_once_from_the_command_line_a_file_and_standard_input() {
    let daemon = daemon();
    make(&mut daemon.connect(), create("work", in_new_tab("t")));

    let inline = muster(&daemon, None, &["lua", "-e", "print('one') return 'two'"]);
    assert_eq!(ok(&inline), "one\ntwo");
    let table = muster(&daemon, None, &["lua", "-e", "return { count = #muster.panes() }"]);
    assert_eq!(serde_json::from_str::<Value>(&ok(&table)).unwrap()["count"], 1);
    assert_eq!(ok(&muster(&daemon, None, &["lua", "-e", "local unused = 1"])), "");

    std::fs::write(daemon.root().join("script.lua"), "local ctx = ...\nreturn ctx.pane").unwrap();
    assert_eq!(ok(&muster(&daemon, Some("work"), &["lua", "script.lua"])), "work");

    let mut piped = cli(&daemon, None, &["lua", "-", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    piped.stdin.take().unwrap().write_all(b"print('said') return { 1, 2 }").unwrap();
    let piped = piped.wait_with_output().unwrap();
    let answer: Value = serde_json::from_str(&ok(&piped)).unwrap();
    assert_eq!(answer, serde_json::json!({ "result": [1, 2], "output": "said\n" }));
}

#[test]
fn a_script_that_fails_or_times_out_says_so_and_exits_with_its_code() {
    let daemon = daemon();
    std::fs::write(daemon.root().join("broken.lua"), "print('before')\nerror('no good')").unwrap();
    let failed = muster(&daemon, None, &["lua", "broken.lua"]);
    assert_eq!(failed.status.code(), Some(1), "{}", complained(&failed));
    assert_eq!(said(&failed), "before");
    assert!(complained(&failed).contains("broken.lua:2: no good"), "{}", complained(&failed));

    let slow = "print('started') muster.exec({'/bin/sleep', '30'})";
    let timed_out = muster(&daemon, None, &["lua", "-e", slow, "--timeout", "300ms"]);
    assert_eq!(timed_out.status.code(), Some(5), "{}", complained(&timed_out));
    assert_eq!(said(&timed_out), "started");
    assert!(complained(&timed_out).contains("--timeout"), "{}", complained(&timed_out));
}

#[test]
fn a_watcher_is_tied_to_its_pane_listed_and_stopped() {
    let daemon = daemon();
    make(&mut daemon.connect(), create("work", in_new_tab("t")));
    let watching = "muster.on('pane.opened', function() end)";

    let loaded =
        muster(&daemon, Some("work"), &["lua", "--watch", "--name", "mine", "-e", watching]);
    let loaded = ok(&loaded);
    assert!(loaded.contains("Loaded `mine`"), "{loaded}");
    assert!(loaded.contains("until pane work closes for good"), "{loaded}");
    assert!(loaded.contains("muster plugin stop mine"), "{loaded}");
    let listed = ok(&muster(&daemon, None, &["plugin", "list"]));
    assert!(listed.contains("mine") && listed.contains("ephemeral"), "{listed}");
    assert!(listed.contains("until pane work closes for good"), "{listed}");

    let nowhere = muster(&daemon, None, &["lua", "--watch", "-e", watching]);
    assert_eq!(nowhere.status.code(), Some(1));
    assert!(complained(&nowhere).contains("--ttl <time>"), "{}", complained(&nowhere));
    let detached = muster(&daemon, Some("work"), &["lua", "--watch", "--detached", "-e", watching]);
    assert_eq!(detached.status.code(), Some(1));

    let timed = muster(&daemon, None, &["lua", "--watch", "--ttl", "4h", "--json", "-e", watching]);
    let timed: Value = serde_json::from_str(&ok(&timed)).unwrap();
    let minted = timed["name"].as_str().unwrap().to_string();
    assert!(minted.starts_with("lua_"), "{timed}");
    assert!(timed["expires_at_ms"].is_u64() && timed["owner_pane"].is_null(), "{timed}");
    let listed = ok(&muster(&daemon, None, &["plugin", "list"]));
    assert!(listed.contains("for another 4h"), "{listed}");

    let broken = muster(&daemon, None, &["lua", "--watch", "--no-ttl", "-e", "error('at load')"]);
    assert_eq!(broken.status.code(), Some(1));
    assert!(complained(&broken).contains("(command line):1:"), "{}", complained(&broken));

    let stopped = ok(&muster(&daemon, None, &["plugin", "stop", "mine"]));
    assert!(!stopped.contains("mine") && stopped.contains(&minted), "{stopped}");
    let all = ok(&muster(&daemon, None, &["plugin", "stop", "--all-ephemeral"]));
    assert_eq!(all, "No plugins.");
    let missing = muster(&daemon, None, &["plugin", "stop", "mine"]);
    assert_eq!(missing.status.code(), Some(1), "{}", complained(&missing));
}
