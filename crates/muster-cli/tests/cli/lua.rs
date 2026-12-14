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

    let none = muster(&daemon, None, &["lua", "-e", "return 1", "--timeout", "0s"]);
    assert_eq!(none.status.code(), Some(1), "{}", complained(&none));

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

    let own =
        ["lua", "--watch", "--detached", "--until-pane-closed", "--name", "own", "-e", watching];
    let own = ok(&muster(&daemon, Some("work"), &own));
    assert!(own.contains("until pane work closes for good"), "{own}");
    ok(&muster(&daemon, None, &["plugin", "stop", "own"]));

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

/// A window whose pane `far` sits on the SSH machine `devenv`, answering every RunLua with
/// what it was asked, as JSON in a script's result or in a watcher's name.
fn window_with_a_far_pane(root: &std::path::Path) -> std::path::PathBuf {
    use muster_proto::{
        LuaRan, LuaWatched, Machine, Request, Response, RosterChanged, RosterPane, RosterTab,
        Window, frame, request, response,
    };
    use prost::Message;

    let app = root.join("app.sock");
    let listener = std::os::unix::net::UnixListener::bind(&app).expect("the test root is writable");
    let window = Window {
        name: "window-1".to_string(),
        install: muster_daemon_proto::install::INSTALL.to_string(),
        daemons: vec![
            Machine { daemon_id: "local".to_string(), ..Machine::default() },
            Machine {
                host: "devenv".to_string(),
                daemon_id: "devenv".to_string(),
                ..Machine::default()
            },
        ],
        roster: Some(RosterChanged {
            tabs: vec![RosterTab {
                panes: vec![RosterPane {
                    pane_id: "far".to_string(),
                    daemon_id: "devenv".to_string(),
                    ..RosterPane::default()
                }],
                ..RosterTab::default()
            }],
            ..RosterChanged::default()
        }),
        ..Window::default()
    };
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Ok(asked) = frame::read_frame(&mut stream, frame::LARGEST_MESSAGE) else {
                continue;
            };
            let payload = match Request::decode(asked.as_slice()).ok().and_then(|r| r.payload) {
                Some(request::Payload::RunLua(run)) => {
                    let heard = serde_json::json!({
                        "daemon": run.daemon_id, "chunk": run.chunk_name, "pane": run.pane,
                        "timeout_ms": run.timeout_ms, "source": run.source,
                    });
                    match run.watch {
                        Some(watch) => response::Payload::LuaWatched(LuaWatched {
                            name: watch.name,
                            daemon_id: "local".to_string(),
                            owner_pane: watch.owner_pane.unwrap_or_default(),
                            expires_at_ms: None,
                        }),
                        None => response::Payload::LuaRan(LuaRan {
                            stdout: "printed\n".to_string(),
                            json: Some(heard.to_string()),
                            ..LuaRan::default()
                        }),
                    }
                }
                _ => response::Payload::Window(window.clone()),
            };
            let answer = Response { payload: Some(payload) };
            let _ = frame::write_frame(&mut stream, &answer.encode_to_vec());
        }
    });
    app
}

#[test]
fn a_pane_on_an_ssh_machine_reaches_the_workstations_daemon_through_the_window() {
    let daemon = daemon();
    let app = window_with_a_far_pane(daemon.root());
    let far = |arguments: &[&str]| {
        cli(&daemon, Some("far"), arguments).env("MUSTER_SOCKET", &app).output().unwrap()
    };

    let relayed = ok(&far(&["lua", "-e", "return 1", "--timeout", "2s", "--json"]));
    let relayed: Value = serde_json::from_str(&relayed).unwrap();
    assert_eq!(relayed["output"], "printed\n");
    assert_eq!(
        relayed["result"],
        serde_json::json!({
            "daemon": "", "chunk": "(command line)", "pane": null, "timeout_ms": 2000,
            "source": "return 1",
        })
    );
    // Its own daemon, named, is asked through the window too, and there the pane is its own.
    let own = ok(&far(&["lua", "-e", "return 1", "--daemon", "devenv", "--json"]));
    let own: Value = serde_json::from_str(&own).unwrap();
    assert_eq!(
        (&own["result"]["daemon"], &own["result"]["pane"]),
        (&"devenv".into(), &"far".into())
    );

    let watching = far(&["lua", "--watch", "--name", "mine", "-e", "muster.on('x', print)"]);
    let watching = ok(&watching);
    assert!(watching.contains("Loaded `mine` on the daemon local"), "{watching}");
    assert!(watching.contains("until pane far closes for good"), "{watching}");

    // With --here the pane's own daemon is dialed, and the window is asked nothing but where
    // the pane is.
    assert_eq!(ok(&far(&["lua", "--here", "-e", "return 'here'"])), "here");
}
