//! `zeno events --json`: NDJSON stream of the daemon API's pane and plugin events.

use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde_json::Value;
use zeno_api as api;
use zeno_api::connection;
use zeno_daemon_proto::{self as proto, input_event, pane_request};
use zeno_harness::requests::{close_request, create, expect, in_new_tab, make, pane, until_text};
use zeno_harness::{Daemon, Input, PATIENCE};

fn command(socket: &Path, home: &Path, arguments: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zeno"));
    cmd.args(arguments)
        .env_clear()
        .env("HOME", home)
        .env("ZENO_HOME", home)
        .env("ZENO_DAEMON_SOCKET", socket)
        .stdin(Stdio::null());
    cmd
}

fn spawn_lines(child: &mut Child) -> Receiver<String> {
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

fn recv_json(rx: &Receiver<String>, waiting_for: &str) -> Value {
    let line = rx
        .recv_timeout(PATIENCE)
        .unwrap_or_else(|error| panic!("timed out waiting for {waiting_for}: {error}"));
    serde_json::from_str(&line)
        .unwrap_or_else(|error| panic!("line was not JSON ({error}): {line}"))
}

fn next_matching(rx: &Receiver<String>, waiting_for: &str, pred: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + PATIENCE;
    let mut seen = Vec::new();
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(line) => {
                let value: Value = serde_json::from_str(&line)
                    .unwrap_or_else(|error| panic!("line was not JSON ({error}): {line}"));
                if pred(&value) {
                    return value;
                }
                seen.push(value);
            }
            Err(_) => break,
        }
    }
    panic!("never received {waiting_for}; saw: {seen:?}");
}

#[test]
fn events_json_streams_snapshot_pane_lifecycle_facts_and_replaced_end() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    until_text(&mut control, "p1", "");

    let home = daemon.root().join("events-home");
    std::fs::create_dir_all(&home).unwrap();
    let mut child = command(daemon.socket_path(), &home, &["events", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("zeno events spawns");
    let lines = spawn_lines(&mut child);

    // Line 1 is the API snapshot.
    let snapshot = recv_json(&lines, "initial snapshot");
    assert_eq!(snapshot["type"], "snapshot", "{snapshot}");
    assert_eq!(snapshot["api"], api::version::API.to_string(), "{snapshot}");
    let epoch = snapshot["epoch"].as_u64().expect("epoch");
    assert!(snapshot["sources"].as_array().is_some_and(|s| !s.is_empty()), "{snapshot}");
    let panes = snapshot["panes"].as_array().expect("panes array");
    let p1 = panes.iter().find(|p| p["pane"] == "p1").expect("p1 in snapshot");
    assert_eq!(p1["state"], "idle", "{p1}");
    assert_eq!(p1["state_source"], "screen", "{p1}");
    assert_eq!(p1["display_state"], "idle", "{p1}");
    assert_eq!(p1["display_state_source"], "screen", "{p1}");
    assert!(p1["display_program_status_id"].is_null(), "{p1}");
    assert_eq!(p1["program_status"], serde_json::json!([]), "{p1}");
    assert!(p1["context_generation"].as_u64().is_some(), "{p1}");
    assert!(p1["state_since_ms"].as_u64().is_some(), "{p1}");
    assert!(p1["rest"]["since_ms"].as_u64().is_some(), "{p1}");

    // Pane creation arrives as pane_appeared with a monotonic sequence number.
    make(&mut control, create("p2", in_new_tab("t2")));
    let appeared = next_matching(&lines, "pane_appeared for p2", |v| {
        v["type"] == "pane_appeared" && v["pane"]["pane"] == "p2"
    });
    assert_eq!(appeared["epoch"], epoch);
    let n1 = appeared["number"].as_u64().expect("number");
    assert!(n1 >= 1);

    // Reporting context_tokens arrives as pane_changed.
    let report = pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        context_used: Some(55.0),
        context_tokens_update: Some(pane_request::report::ContextTokensUpdate::ContextTokens(
            410_000,
        )),
        ..Default::default()
    };
    expect(&mut control, pane(pane_request::Request::Report(report)), proto::Outcome::Done);
    let reported = next_matching(&lines, "pane_changed with context_tokens", |v| {
        v["type"] == "pane_changed"
            && v["pane"]["pane"] == "p1"
            && v["pane"]["facts"]["context_tokens"] == 410_000
    });
    let n2 = reported["number"].as_u64().expect("number");
    assert!(n2 > n1, "expected increasing sequence numbers: {n1} -> {n2}");

    // The next pane change carries the timestamp of input accepted before it.
    let mut input = Input::connect(daemon.socket_path());
    input.send(
        "p2",
        input_event::Input::Send(input_event::Send {
            text: "echo hi".into(),
            enter: true,
            ..Default::default()
        }),
    );
    until_text(&mut control, "p2", "hi");
    let quiet = pane(pane_request::Request::Quiet(pane_request::Quiet {
        pane: "p2".to_string(),
        quiet: true,
    }));
    expect(&mut control, quiet, proto::Outcome::Done);
    let typed = next_matching(&lines, "pane_changed with last_input_at_ms", |v| {
        v["type"] == "pane_changed"
            && v["pane"]["pane"] == "p2"
            && v["pane"]["quiet"] == true
            && v["pane"]["last_input_at_ms"].as_u64().is_some()
    });
    let n3 = typed["number"].as_u64().expect("number");
    assert!(n3 > n2);
    let home_daemon = snapshot["sources"][0]["source"]["daemon"].as_str().expect("home identity");
    assert_osc7501_and_conversation(&mut control, &mut input, &lines, home_daemon);

    // Closing p2 arrives as pane_closed.
    expect(&mut control, close_request("p2"), proto::Outcome::Done);
    let closed = next_matching(&lines, "pane_closed for p2", |v| {
        v["type"] == "pane_closed" && v["pane"] == "p2"
    });
    assert!(closed["number"].as_u64().expect("number") > n3);

    // Replacing the daemon ends the stream with reason "replaced" and resubscribe=true.
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let ended = next_matching(&lines, "ended(replaced)", |v| v["type"] == "ended");
    assert_eq!(ended["reason"], "replaced", "{ended}");
    assert_eq!(ended["resubscribe"], true, "{ended}");
    assert_eq!(ended["epoch"], epoch, "{ended}");

    let status = child.wait().expect("child exits");
    assert_eq!(status.code(), Some(3), "replaced ends with exit 3 (safe to reconnect)");
}

fn assert_osc7501_and_conversation(
    control: &mut zeno_harness::Control,
    input: &mut Input,
    lines: &Receiver<String>,
    home: &str,
) {
    // An OSC 7501 report updates display_state and program_status while leaving detector state alone.
    input.send(
        "p2",
        input_event::Input::Send(input_event::Send {
            text: "printf '\\033]7501;state=error:id=build/test:app=ci:msg=RmFpbGVk\\007'".into(),
            enter: true,
            ..Default::default()
        }),
    );
    let osc = next_matching(lines, "pane_changed with OSC 7501 program_status", |v| {
        v["type"] == "pane_changed"
            && v["pane"]["pane"] == "p2"
            && v["pane"]["display_state"] == "error"
    });
    assert_eq!(osc["pane"]["state"], "unknown", "{osc}");
    assert_eq!(osc["pane"]["display_state_source"], "osc7501", "{osc}");
    assert_eq!(osc["pane"]["display_program_status_id"], "build/test", "{osc}");
    assert_eq!(osc["pane"]["program_status"][0]["id"], "build/test", "{osc}");
    assert_eq!(osc["pane"]["program_status"][0]["state"], "error", "{osc}");
    assert_eq!(osc["pane"]["program_status"][0]["app"], "ci", "{osc}");
    assert_eq!(osc["pane"]["program_status"][0]["message"], "Failed", "{osc}");
    assert_eq!(osc["pane"]["program_status"][0]["source"], "osc7501", "{osc}");

    // A conversation pane projects `conversation.daemon` directly from the API schema. Its
    // home is named by the daemon's identity, as the snapshot's source gives it.
    expect(
        control,
        pane(pane_request::Request::CreateConversation(pane_request::CreateConversation {
            pane: "c1".into(),
            placement: Some(in_new_tab("t3")),
            conversation: Some(proto::ConversationTarget {
                daemon: home.to_string(),
                group: "review".into(),
            }),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
    let convo = next_matching(lines, "pane_appeared for conversation pane c1", |v| {
        v["type"] == "pane_appeared" && v["pane"]["pane"] == "c1"
    });
    assert_eq!(convo["pane"]["conversation"]["daemon"], home, "{convo}");
    assert_eq!(convo["pane"]["conversation"]["group"], "review", "{convo}");
}

#[test]
fn events_json_exits_zero_immediately_when_reader_closes_stdout_on_quiet_daemon() {
    let daemon = Daemon::start_built();
    let home = daemon.root().join("pipe-home");
    std::fs::create_dir_all(&home).unwrap();
    let mut child = command(daemon.socket_path(), &home, &["events", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("zeno events spawns");

    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    reader.read_line(&mut first).expect("snapshot line");
    let snapshot: Value = serde_json::from_str(&first).expect("valid json");
    assert_eq!(snapshot["type"], "snapshot");
    // Drop stdout reader to simulate `| head -n 1` with NO subsequent daemon activity.
    drop(reader);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "zeno events hung on a quiet daemon after stdout closed"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(0), "broken pipe exits 0");
}

#[test]
fn events_json_exits_zero_when_ended_arrives_after_stdout_closes() {
    let dir = std::env::temp_dir().join(format!("zeno-events-pipe-ended-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("fake-api.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (closed_tx, closed_rx) = mpsc::channel();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = connection::receive::<api::Hello>(&mut stream).unwrap().unwrap();
        let welcome = api::HelloAnswer {
            answer: Some(api::hello_answer::Answer::Welcome(api::Welcome {
                api: Some(api::version::API),
                machine: Some(api::Machine {
                    source: Some(api::Source { daemon: "d-test".into(), instance: 1 }),
                    name: "local".into(),
                    version: "0.0.0".into(),
                    features: None,
                }),
            })),
        };
        connection::send(&mut stream, &welcome).unwrap();
        let req = connection::receive::<api::Request>(&mut stream).unwrap().unwrap();
        let answer = api::DaemonMessage {
            message: Some(api::daemon_message::Message::Answer(api::Answer {
                correlation: req.correlation,
                outcome: api::Outcome::Done.into(),
                epoch: 1,
                through: 0,
                detail: Some(api::answer::Detail::Snapshot(api::Snapshot {
                    epoch: 1,
                    through: 0,
                    ..api::Snapshot::default()
                })),
                ..api::Answer::default()
            })),
        };
        connection::send(&mut stream, &answer).unwrap();
        let _ = closed_rx.recv_timeout(Duration::from_secs(5));
        let mut ended = api::Ended { epoch: 1, reached: 0, ..api::Ended::default() };
        ended.set_reason(api::ended::Reason::Replaced);
        let _ = connection::send(
            &mut stream,
            &api::DaemonMessage { message: Some(api::daemon_message::Message::Ended(ended)) },
        );
    });

    let mut child = command(&socket, &dir, &["events", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("runs");
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    reader.read_line(&mut first).expect("snapshot line");
    drop(reader);
    let _ = closed_tx.send(());

    let status = child.wait().expect("child exits");
    let _ = server.join();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(status.code(), Some(0), "broken pipe before Ended still exits 0");
}

#[test]
fn events_json_snapshot_api_tracks_client_schema_across_mixed_minor_daemons() {
    let current_minor = api::version::API.minor;
    for daemon_minor in [current_minor, current_minor + 1] {
        let dir = std::env::temp_dir()
            .join(format!("zeno-events-mixed-{daemon_minor}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("fake-api.sock");
        let listener = UnixListener::bind(&socket).unwrap();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = connection::receive::<api::Hello>(&mut stream).unwrap().unwrap();
            let welcome = api::HelloAnswer {
                answer: Some(api::hello_answer::Answer::Welcome(api::Welcome {
                    api: Some(api::Version { major: 0, minor: daemon_minor }),
                    machine: Some(api::Machine {
                        source: Some(api::Source { daemon: "d-test".into(), instance: 1 }),
                        name: "local".into(),
                        version: "0.0.0".into(),
                        features: None,
                    }),
                })),
            };
            connection::send(&mut stream, &welcome).unwrap();
            let req = connection::receive::<api::Request>(&mut stream).unwrap().unwrap();
            let Some(api::request::Request::Api(api::ApiRequest {
                request: Some(api::api_request::Request::Subscribe(subscribe)),
            })) = req.request
            else {
                panic!("expected a subscribe request, got {:?}", req.request);
            };
            assert_eq!(
                subscribe.topics,
                vec![
                    i32::from(api::Topic::Panes),
                    i32::from(api::Topic::Machines),
                    i32::from(api::Topic::Plugins),
                ]
            );
            let answer = api::DaemonMessage {
                message: Some(api::daemon_message::Message::Answer(api::Answer {
                    correlation: req.correlation,
                    outcome: api::Outcome::Done.into(),
                    epoch: 1,
                    through: 0,
                    detail: Some(api::answer::Detail::Snapshot(api::Snapshot {
                        epoch: 1,
                        through: 0,
                        topics: subscribe.topics,
                        machine_links: vec![api::MachineLink {
                            name: "devenv".into(),
                            state: api::MachineLinkState::Connected.into(),
                            detail: String::new(),
                            source: Some(api::Source { daemon: "d2".into(), instance: 2 }),
                        }],
                        ..api::Snapshot::default()
                    })),
                    ..api::Answer::default()
                })),
            };
            connection::send(&mut stream, &answer).unwrap();
            let mut ended = api::Ended { epoch: 1, reached: 0, ..api::Ended::default() };
            ended.set_reason(api::ended::Reason::Stopping);
            connection::send(
                &mut stream,
                &api::DaemonMessage { message: Some(api::daemon_message::Message::Ended(ended)) },
            )
            .unwrap();
        });

        let output = command(&socket, &dir, &["events", "--json"]).output().expect("runs");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(output.status.code(), Some(3));
        let first = String::from_utf8_lossy(&output.stdout).lines().next().unwrap().to_string();
        let snapshot: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(snapshot["api"], api::version::API.to_string(), "{snapshot}");
        assert_eq!(snapshot["daemon_api"], format!("0.{daemon_minor}"), "{snapshot}");
        assert_eq!(snapshot["plugin_records"], serde_json::json!([]), "{snapshot}");
    }
}

#[test]
fn events_json_reports_fell_behind_and_exits_3() {
    let dir = std::env::temp_dir().join(format!("zeno-events-fell-behind-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("fake-api.sock");
    let listener = UnixListener::bind(&socket).unwrap();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let hello = connection::receive::<api::Hello>(&mut stream).unwrap().unwrap();
        assert_eq!(hello.kind(), api::Kind::Api);
        let welcome = api::HelloAnswer {
            answer: Some(api::hello_answer::Answer::Welcome(api::Welcome {
                api: Some(api::version::API),
                machine: Some(api::Machine {
                    source: Some(api::Source { daemon: "d-test".into(), instance: 1 }),
                    name: "local".into(),
                    version: "0.0.0".into(),
                    features: None,
                }),
            })),
        };
        connection::send(&mut stream, &welcome).unwrap();
        let req = connection::receive::<api::Request>(&mut stream).unwrap().unwrap();
        let answer = api::DaemonMessage {
            message: Some(api::daemon_message::Message::Answer(api::Answer {
                correlation: req.correlation,
                outcome: api::Outcome::Done.into(),
                epoch: 5,
                through: 0,
                detail: Some(api::answer::Detail::Snapshot(api::Snapshot {
                    epoch: 5,
                    through: 0,
                    ..api::Snapshot::default()
                })),
                ..api::Answer::default()
            })),
        };
        connection::send(&mut stream, &answer).unwrap();
        let mut ended = api::Ended {
            epoch: 5,
            reached: 42,
            detail: "client passed its budget".into(),
            ..api::Ended::default()
        };
        ended.set_reason(api::ended::Reason::FellBehind);
        connection::send(
            &mut stream,
            &api::DaemonMessage { message: Some(api::daemon_message::Message::Ended(ended)) },
        )
        .unwrap();
    });

    let output = command(&socket, &dir, &["events", "--json"]).output().expect("runs");
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(output.status.code(), Some(3));
    let lines: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["type"], "snapshot");
    assert_eq!(lines[1]["type"], "ended");
    assert_eq!(lines[1]["reason"], "fell_behind");
    assert_eq!(lines[1]["epoch"], 5);
    assert_eq!(lines[1]["reached"], 42);
    assert_eq!(lines[1]["resubscribe"], true);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("fell behind"), "{stderr}");
}

#[test]
fn events_refuses_window_flag_and_exits_3_when_no_daemon_answers() {
    let dir = std::env::temp_dir().join(format!("zeno-events-errors-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let missing = dir.join("missing.sock");

    let refused = command(&missing, &dir, &["--window", "window-2", "events", "--json"])
        .output()
        .expect("runs");
    assert_eq!(refused.status.code(), Some(1));
    let err = String::from_utf8_lossy(&refused.stderr);
    assert!(err.contains("--window"), "{err}");

    let unreachable = command(&missing, &dir, &["events", "--json"]).output().expect("runs");
    assert_eq!(unreachable.status.code(), Some(3));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn events_text_mode_prints_readable_lines() {
    let daemon = Daemon::start_built();
    let home = daemon.root().join("text-home");
    std::fs::create_dir_all(&home).unwrap();
    let mut child = command(daemon.socket_path(), &home, &["events"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("zeno events spawns");
    let lines = spawn_lines(&mut child);

    let first = lines.recv_timeout(PATIENCE).expect("snapshot line");
    assert!(first.starts_with("snapshot "), "{first}");

    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let deadline = std::time::Instant::now() + PATIENCE;
    let mut saw_appeared = false;
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        if let Ok(line) = lines.recv_timeout(left)
            && line.contains("pane_appeared")
            && line.contains("p1")
        {
            saw_appeared = true;
            break;
        }
    }
    assert!(saw_appeared, "never saw pane_appeared in human mode");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn an_action_gets_the_file_that_a_path_names() {
    const PLUGIN: &[(&str, &str)] = &[
        ("plugin.toml", "name = \"test\"\nversion = \"1.0.0\"\napi = \"0.14\"\n"),
        (
            "init.lua",
            r#"
zeno.action("show", { title = "Show", args = { file = { type = "file" } } }, function(ctx)
  return { json = { file = ctx.args.file } }
end)
"#,
        ),
    ];
    let daemon = Daemon::start_with_plugins(zeno_harness::built_daemon(), &[("test", PLUGIN)]);
    let home = daemon.root();
    let run = |word: &str| {
        let argv = ["action", "run", "test.show", word, "--json"];
        command(daemon.socket_path(), home, &argv).current_dir("/usr").output().unwrap()
    };
    let shown = run("file=lib/../bin");
    assert!(shown.status.success(), "{shown:?}\n{}", plugins_and_log(&daemon));
    let shown: Value = serde_json::from_slice(&shown.stdout).unwrap();
    let file = &shown["json"]["file"];
    assert_eq!(file["path"], "/usr/bin", "{shown}");
    assert!(file["daemon"].as_str().is_some_and(|daemon| !daemon.is_empty()), "{shown}");

    let nowhere = run("file=nowhere:/etc/hosts");
    assert!(!nowhere.status.success(), "{nowhere:?}");
    let said = String::from_utf8_lossy(&nowhere.stderr);
    assert!(said.contains("no machine called nowhere"), "{said}\n{}", plugins_and_log(&daemon));
}

/// Which plugins a daemon runs and what it logged, for a test that failed for want of one.
fn plugins_and_log(daemon: &Daemon) -> String {
    let listed =
        command(daemon.socket_path(), daemon.root(), &["plugin", "list", "--json"]).output();
    let log = std::fs::read_to_string(daemon.root().join("daemon.log"));
    format!("plugins: {listed:?}\nlog: {}", log.unwrap_or_default())
}

#[test]
fn action_cli_lists_and_runs_a_lua_action_and_events_stream_its_publications() {
    const PLUGIN: &[(&str, &str)] = &[
        ("plugin.toml", "name = \"test\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        (
            "init.lua",
            r#"
zeno.action("publish", { title = "Publish", args = { count = { type = "int", required = true } } }, function(ctx)
  assert(zeno.set_record("status", "count", { count = ctx.args.count, ratio = 1.0 }))
  assert(zeno.emit("status", "changed", { count = ctx.args.count }))
  assert(zeno.delete_record("status", "count"))
  return { text = "published", json = { caller = ctx.caller, count = ctx.args.count } }
end)
"#,
        ),
    ];
    let daemon = Daemon::start_with_plugins(zeno_harness::built_daemon(), &[("test", PLUGIN)]);
    let home = daemon.root();
    let listing =
        command(daemon.socket_path(), home, &["action", "list", "--json"]).output().unwrap();
    assert!(listing.status.success(), "{listing:?}");
    let published: Value = serde_json::from_slice(&listing.stdout).unwrap();
    // With no window, the listing also holds every core action, marked as needing one.
    let listed = published["actions"].as_array().expect("a list of actions");
    assert!(listed.iter().any(|action| action["id"] == "test.publish"), "{published}");

    let mut stream = command(daemon.socket_path(), home, &["events", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = spawn_lines(&mut stream);
    let snapshot = recv_json(&lines, "first plugin snapshot");
    assert_eq!(snapshot["plugin_records"], serde_json::json!([]));
    let run = command(
        daemon.socket_path(),
        home,
        &["action", "run", "test.publish", "count=9007199254740993", "--json"],
    )
    .output()
    .unwrap();
    assert!(run.status.success(), "{run:?}");
    let ran: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(
        ran["json"],
        serde_json::json!({ "caller": "cli", "count": 9_007_199_254_740_993_i64 })
    );

    let record = recv_json(&lines, "record set");
    assert_eq!(record["type"], "plugin_record_set");
    assert_eq!(
        record["record"]["value"],
        serde_json::json!({"count": 9_007_199_254_740_993_i64, "ratio": 1.0})
    );
    assert!(!record["record"]["durable"].as_bool().unwrap());
    assert_eq!(record["record"]["source"], record["source"]);
    let event = recv_json(&lines, "plugin event");
    assert_eq!(event["type"], "plugin_event");
    assert_eq!(event["event"]["name"], "changed");
    assert_eq!(event["event"]["namespace"], "status");
    assert_eq!(event["event"]["source"], event["source"]);
    assert_eq!(event["event"]["value"]["count"], 9_007_199_254_740_993_i64);
    let removed = recv_json(&lines, "record removed");
    assert_eq!(removed["type"], "plugin_record_removed");
    assert_eq!(removed["record"]["source"], removed["source"]);
    assert!(
        removed["record"]["at_ms"].as_u64().unwrap()
            >= record["record"]["set_at_ms"].as_u64().unwrap()
    );

    stream.kill().unwrap();
    stream.wait().unwrap();
}

fn serve_machine_link_stream(listener: &UnixListener) {
    let (mut stream, _) = listener.accept().unwrap();
    let _ = connection::receive::<api::Hello>(&mut stream).unwrap().unwrap();
    let welcome = api::HelloAnswer {
        answer: Some(api::hello_answer::Answer::Welcome(api::Welcome {
            api: Some(api::version::API),
            machine: Some(api::Machine {
                source: Some(api::Source { daemon: "d1".into(), instance: 1 }),
                name: "local".into(),
                version: "0.0.0".into(),
                features: None,
            }),
        })),
    };
    connection::send(&mut stream, &welcome).unwrap();
    let req = connection::receive::<api::Request>(&mut stream).unwrap().unwrap();
    let Some(api::request::Request::Api(api::ApiRequest {
        request: Some(api::api_request::Request::Subscribe(subscribe)),
    })) = req.request
    else {
        panic!("expected a subscribe request, got {:?}", req.request);
    };
    assert!(
        subscribe.topics.contains(&i32::from(api::Topic::Machines)),
        "expected TOPIC_MACHINES in {:?}",
        subscribe.topics
    );
    let answer = api::DaemonMessage {
        message: Some(api::daemon_message::Message::Answer(api::Answer {
            correlation: req.correlation,
            outcome: api::Outcome::Done.into(),
            epoch: 1,
            through: 0,
            detail: Some(api::answer::Detail::Snapshot(api::Snapshot {
                epoch: 1,
                through: 0,
                topics: subscribe.topics,
                machine_links: vec![api::MachineLink {
                    name: "devenv".into(),
                    state: api::MachineLinkState::Connected.into(),
                    detail: String::new(),
                    source: Some(api::Source { daemon: "d2".into(), instance: 2 }),
                }],
                ..api::Snapshot::default()
            })),
            ..api::Answer::default()
        })),
    };
    connection::send(&mut stream, &answer).unwrap();
    let link_event = api::DaemonMessage {
        message: Some(api::daemon_message::Message::Event(api::Event {
            epoch: 1,
            number: 1,
            source: Some(api::Source { daemon: "d1".into(), instance: 1 }),
            event: Some(api::event::Event::MachineLinkChanged(api::MachineLinkChanged {
                link: Some(api::MachineLink {
                    name: "devenv".into(),
                    state: api::MachineLinkState::Unreachable.into(),
                    detail: "connection lost".into(),
                    source: Some(api::Source { daemon: "d2".into(), instance: 2 }),
                }),
                removed: false,
            })),
            ..api::Event::default()
        })),
    };
    connection::send(&mut stream, &link_event).unwrap();
    let mut ended = api::Ended { epoch: 1, reached: 1, ..api::Ended::default() };
    ended.set_reason(api::ended::Reason::Stopping);
    connection::send(
        &mut stream,
        &api::DaemonMessage { message: Some(api::daemon_message::Message::Ended(ended)) },
    )
    .unwrap();
}

#[test]
fn events_streams_machine_link_changed_in_json_and_text() {
    for json_mode in [true, false] {
        let dir = std::env::temp_dir()
            .join(format!("zeno-events-machine-link-{json_mode}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("fake-api.sock");
        let listener = UnixListener::bind(&socket).unwrap();

        let server = std::thread::spawn(move || serve_machine_link_stream(&listener));

        let args: &[&str] = if json_mode { &["events", "--json"] } else { &["events"] };
        let output = command(&socket, &dir, args).output().expect("runs");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(output.status.code(), Some(3));
        let stdout = String::from_utf8_lossy(&output.stdout);
        let first = stdout.lines().next().expect("snapshot line");
        let second = stdout.lines().nth(1).expect("machine_link_changed line");
        if json_mode {
            let snapshot: Value = serde_json::from_str(first).unwrap();
            assert_eq!(snapshot["machine_links"][0]["name"], "devenv", "{snapshot}");
            assert_eq!(snapshot["machine_links"][0]["state"], "connected", "{snapshot}");
            assert_eq!(snapshot["machine_links"][0]["source"]["daemon"], "d2", "{snapshot}");
            let value: Value = serde_json::from_str(second).unwrap();
            assert_eq!(value["type"], "machine_link_changed", "{value}");
            assert_eq!(value["machine_link"]["link"]["name"], "devenv", "{value}");
            assert_eq!(value["machine_link"]["link"]["state"], "unreachable", "{value}");
            assert_eq!(value["machine_link"]["link"]["detail"], "connection lost", "{value}");
            assert_eq!(value["machine_link"]["removed"], false, "{value}");
        } else {
            assert_eq!(second, "1  machine_link_changed  devenv  unreachable  connection lost");
        }
    }
}
