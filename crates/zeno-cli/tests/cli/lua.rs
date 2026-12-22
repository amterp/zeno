//! `zeno lua` against a real zeno-daemon, with no window anywhere: code run once from the
//! command line, a file and standard input, and a watcher loaded, listed and stopped.

use std::io::Write;
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use zeno_harness::Daemon;
use zeno_harness::requests::{create, in_new_tab, make};

fn daemon() -> Daemon {
    Daemon::start_with_plugins(zeno_harness::built_daemon(), &[])
}

fn cli(daemon: &Daemon, pane: Option<&str>, arguments: &[&str]) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_zeno"));
    cli.args(arguments)
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .current_dir(daemon.root())
        .stdin(Stdio::null());
    if let Some(pane) = pane {
        cli.env("ZENO_PANE", pane);
    }
    cli
}

fn zeno(daemon: &Daemon, pane: Option<&str>, arguments: &[&str]) -> Output {
    cli(daemon, pane, arguments).output().expect("zeno runs")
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

    let inline = zeno(&daemon, None, &["lua", "-e", "print('one') return 'two'"]);
    assert_eq!(ok(&inline), "one\ntwo");
    let table = zeno(&daemon, None, &["lua", "-e", "return { count = #zeno.panes() }"]);
    assert_eq!(serde_json::from_str::<Value>(&ok(&table)).unwrap()["count"], 1);
    assert_eq!(ok(&zeno(&daemon, None, &["lua", "-e", "local unused = 1"])), "");

    std::fs::write(daemon.root().join("script.lua"), "local ctx = ...\nreturn ctx.pane").unwrap();
    assert_eq!(ok(&zeno(&daemon, Some("work"), &["lua", "script.lua"])), "work");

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
    let failed = zeno(&daemon, None, &["lua", "broken.lua"]);
    assert_eq!(failed.status.code(), Some(1), "{}", complained(&failed));
    assert_eq!(said(&failed), "before");
    assert!(complained(&failed).contains("broken.lua:2: no good"), "{}", complained(&failed));

    let none = zeno(&daemon, None, &["lua", "-e", "return 1", "--timeout", "0s"]);
    assert_eq!(none.status.code(), Some(1), "{}", complained(&none));

    let slow = "print('started') zeno.exec({'/bin/sleep', '30'})";
    let timed_out = zeno(&daemon, None, &["lua", "-e", slow, "--timeout", "300ms"]);
    assert_eq!(timed_out.status.code(), Some(5), "{}", complained(&timed_out));
    assert_eq!(said(&timed_out), "started");
    assert!(complained(&timed_out).contains("--timeout"), "{}", complained(&timed_out));
}

#[test]
fn a_watcher_is_tied_to_its_pane_listed_and_stopped() {
    let daemon = daemon();
    make(&mut daemon.connect(), create("work", in_new_tab("t")));
    let watching = "zeno.on('pane.opened', function() end)";

    let loaded = zeno(&daemon, Some("work"), &["lua", "--watch", "--name", "mine", "-e", watching]);
    let loaded = ok(&loaded);
    assert!(loaded.contains("Loaded `mine`"), "{loaded}");
    assert!(loaded.contains("until pane work closes for good"), "{loaded}");
    assert!(loaded.contains("zeno plugin stop mine"), "{loaded}");
    let listed = ok(&zeno(&daemon, None, &["plugin", "list"]));
    assert!(listed.contains("mine") && listed.contains("ephemeral"), "{listed}");
    assert!(listed.contains("until pane work closes for good"), "{listed}");

    let own =
        ["lua", "--watch", "--detached", "--until-pane-closed", "--name", "own", "-e", watching];
    let own = ok(&zeno(&daemon, Some("work"), &own));
    assert!(own.contains("until pane work closes for good"), "{own}");
    ok(&zeno(&daemon, None, &["plugin", "stop", "own"]));

    let nowhere = zeno(&daemon, None, &["lua", "--watch", "-e", watching]);
    assert_eq!(nowhere.status.code(), Some(1));
    assert!(complained(&nowhere).contains("--ttl <time>"), "{}", complained(&nowhere));
    let detached = zeno(&daemon, Some("work"), &["lua", "--watch", "--detached", "-e", watching]);
    assert_eq!(detached.status.code(), Some(1));

    let timed = zeno(&daemon, None, &["lua", "--watch", "--ttl", "4h", "--json", "-e", watching]);
    let timed: Value = serde_json::from_str(&ok(&timed)).unwrap();
    let minted = timed["name"].as_str().unwrap().to_string();
    assert!(minted.starts_with("lua_"), "{timed}");
    assert!(timed["expires_at_ms"].is_u64() && timed["owner_pane"].is_null(), "{timed}");
    let listed = ok(&zeno(&daemon, None, &["plugin", "list"]));
    assert!(listed.contains("for another 4h"), "{listed}");

    let broken = zeno(&daemon, None, &["lua", "--watch", "--no-ttl", "-e", "error('at load')"]);
    assert_eq!(broken.status.code(), Some(1));
    assert!(complained(&broken).contains("(command line):1:"), "{}", complained(&broken));

    let stopped = ok(&zeno(&daemon, None, &["plugin", "stop", "mine"]));
    assert!(!stopped.contains("mine") && stopped.contains(&minted), "{stopped}");
    let all = ok(&zeno(&daemon, None, &["plugin", "stop", "--all-ephemeral"]));
    assert_eq!(all, "No plugins.");
    let missing = zeno(&daemon, None, &["plugin", "stop", "mine"]);
    assert_eq!(missing.status.code(), Some(1), "{}", complained(&missing));
}

/// A window whose pane `far` sits on the SSH machine `devenv`, answering every RunLua with
/// what it was asked, as JSON in a script's result or in a watcher's name.
fn window_with_a_far_pane(root: &std::path::Path) -> std::path::PathBuf {
    use prost::Message;
    use zeno_proto::{
        LuaRan, LuaWatched, Machine, Request, Response, RosterChanged, RosterPane, RosterTab,
        Window, frame, request, response,
    };

    let app = root.join("app.sock");
    let listener = std::os::unix::net::UnixListener::bind(&app).expect("the test root is writable");
    let window = Window {
        name: "window-1".to_string(),
        install: zeno_daemon_proto::install::INSTALL.to_string(),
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

/// An app attached to one daemon on its own machine, which it calls `workstation`.
fn app_of(daemon: &Daemon) -> std::path::PathBuf {
    use prost::Message;
    use zeno_proto::{Machine, Response, Window, frame, response};

    let app = daemon.root().join("app.sock");
    let listener = std::os::unix::net::UnixListener::bind(&app).expect("the test root is writable");
    let window = Window {
        name: "window-1".to_string(),
        install: zeno_daemon_proto::install::INSTALL.to_string(),
        daemons: vec![Machine {
            daemon_id: "workstation".to_string(),
            socket: daemon.socket_path().to_string_lossy().into_owned(),
            ..Machine::default()
        }],
        ..Window::default()
    };
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = frame::read_frame(&mut stream, frame::LARGEST_MESSAGE);
            let answer = Response { payload: Some(response::Payload::Window(window.clone())) };
            let _ = frame::write_frame(&mut stream, &answer.encode_to_vec());
        }
    });
    app
}

/// A pane of one Zeno asking another, named with `--socket`: its pane means nothing there, and
/// what it leaves there acts on that Zeno.
#[test]
fn another_zeno_named_by_its_socket_is_not_told_of_this_pane() {
    let (here, there) = (daemon(), daemon());
    make(&mut here.connect(), create("mine", in_new_tab("t")));
    make(&mut there.connect(), create("theirs", in_new_tab("t")));
    let app = app_of(&there);
    let ask = |arguments: &[&str]| {
        let named = [&["--socket", app.to_str().unwrap()], arguments].concat();
        cli(&here, Some("mine"), &named).env("ZENO_SOCKET", "/tmp/not-this-one").output().unwrap()
    };

    let read = "return { pane = (...).pane or 'none', only = zeno.panes()[1].pane }";
    let heard: Value = serde_json::from_str(&ok(&ask(&["lua", "-e", read]))).unwrap();
    assert_eq!(heard, serde_json::json!({ "pane": "none", "only": "theirs" }));

    let watch = ["lua", "--watch", "--name", "w", "-e", "zeno.on('x', print)"];
    let untied = ask(&watch);
    assert_eq!(untied.status.code(), Some(1), "{}", said(&untied));
    assert!(complained(&untied).contains("outside that Zeno's panes"), "{}", complained(&untied));

    ok(&ask(&[
        "schedule",
        "add",
        "--in",
        "3h",
        "--id",
        "later",
        "--",
        "sh",
        "-c",
        "echo $ZENO_SOCKET >&2; exit 1",
    ]));
    ok(&ask(&["schedule", "run", "later"]));
    let ran = zeno_harness::until_some("the run to end", || {
        let shown = ok(&ask(&["schedule", "show", "later", "--json"]));
        let shown: Value = serde_json::from_str(&shown).unwrap();
        (!shown["last_run"].is_null()).then_some(shown)
    });
    assert_eq!(ran["last_run"]["stderr_tail"], format!("{}\n", app.display()));

    // The app the pane is in, named outright, still knows the pane.
    let own = app_of(&here);
    let own = ["--socket", own.to_str().unwrap(), "lua", "-e", "return (...).pane"];
    assert_eq!(ok(&zeno(&here, Some("mine"), &own)), "mine");
}

#[test]
fn a_pane_on_an_ssh_machine_reaches_the_workstations_daemon_through_the_window() {
    let daemon = daemon();
    let app = window_with_a_far_pane(daemon.root());
    let far = |arguments: &[&str]| {
        cli(&daemon, Some("far"), arguments).env("ZENO_SOCKET", &app).output().unwrap()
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

    let watching = far(&["lua", "--watch", "--name", "mine", "-e", "zeno.on('x', print)"]);
    let watching = ok(&watching);
    assert!(watching.contains("Loaded `mine` on the daemon local"), "{watching}");
    assert!(watching.contains("until pane far closes for good"), "{watching}");

    // With --here the pane's own daemon is dialed, and the window is asked nothing but where
    // the pane is.
    assert_eq!(ok(&far(&["lua", "--here", "-e", "return 'here'"])), "here");
}
