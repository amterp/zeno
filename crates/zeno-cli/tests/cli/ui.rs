use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use serde_json::Value;
use zeno_daemon_proto as proto;
use zeno_daemon_proto::control_message::Message;
use zeno_daemon_proto::overlay_stream::Change;
use zeno_harness::{Control, Daemon, PATIENCE};

fn cli(daemon: &Daemon) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeno"));
    command
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .current_dir(daemon.root());
    command
}

fn next_stream(app: &mut Control) -> Change {
    loop {
        match app.next_message(PATIENCE).expect("overlay stream is live") {
            Message::Overlays(stream) => return stream.change.expect("a stream change"),
            Message::Event(_) => {}
            other => panic!("expected an overlay change, got {other:?}"),
        }
    }
}

#[test]
fn json_publisher_keeps_its_card_until_interrupted() {
    let daemon = Daemon::start_with_plugins(zeno_harness::built_daemon(), &[]);
    let mut app = daemon.connect();
    let subscribe = proto::session_request::Subscribe {
        attends: true,
        runs_core_actions: true,
        overlay_features: zeno_core::overlay::RUNTIME.to_wire(),
        ..Default::default()
    };
    let sub = app.ask(proto::request::Service::Session(proto::SessionRequest {
        request: Some(proto::session_request::Request::Subscribe(subscribe)),
    }));
    assert_eq!(sub.outcome(), proto::Outcome::Done);
    let follow =
        proto::overlay_request::Request::Follow(proto::FollowOverlays { foreground: true });
    app.send(proto::request::Service::Overlay(proto::OverlayRequest { request: Some(follow) }));
    assert!(matches!(next_stream(&mut app), Change::Snapshot(_)));
    assert!(
        matches!(app.next_message(PATIENCE), Some(Message::Answer(answer)) if answer.outcome() == proto::Outcome::Done)
    );

    std::fs::write(
        daemon.root().join("build.json"),
        r#"{
      "window": "window-1", "at": {"role": "window", "position": "top_right"},
      "card": {"title": "Build", "actions": [{"id": "stop", "label": "Stop"}]}
    }"#,
    )
    .unwrap();
    let mut publisher = cli(&daemon)
        .args(["ui", "overlay", "build", "--file", "build.json", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(publisher.stdout.take().unwrap()).lines();
    let Change::Upsert(publication) = next_stream(&mut app) else {
        panic!("the publisher did not send an overlay");
    };
    let accepted: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(accepted["generation"].as_u64(), Some(publication.generation));
    let response = cli(&daemon)
        .args([
            "ui",
            "respond",
            accepted["handle"].as_str().unwrap(),
            &publication.generation.to_string(),
            "stop",
        ])
        .output()
        .unwrap();
    assert!(response.status.success(), "{response:?}");
    let feedback: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(feedback["signal"], "button");
    assert_eq!(feedback["origin"], "script");

    // SAFETY: the pid belongs to the publisher child, which remains ours until wait.
    assert_eq!(unsafe { libc::kill(i32::try_from(publisher.id()).unwrap(), libc::SIGINT) }, 0);
    assert!(
        matches!(next_stream(&mut app), Change::Withdrawn(card) if card.generation == publication.generation)
    );
    assert!(!publisher.wait().unwrap().success());
}
