use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::persistence::until_restored;
use crate::support::*;

fn watch(client: &mut Api, cwd: &Path, args: &[&str]) -> api::PluginActionOutcome {
    let asked = client.ask(api::request::Request::Plugin(api::PluginRequest {
        request: Some(api::plugin_request::Request::RunCommand(api::RunPluginCommand {
            argv: std::iter::once("watch").chain(args.iter().copied()).map(str::to_owned).collect(),
            cwd: cwd.display().to_string(),
            json: args.first() == Some(&"show"),
            ..api::RunPluginCommand::default()
        })),
    }));
    let Some(api::answer::Detail::PluginCommandOutcome(outcome)) = asked.answer.detail else {
        panic!("expected a watch command outcome, got {:?}", asked.answer);
    };
    assert_eq!(outcome.exit, 0, "{outcome:?}");
    outcome
}

fn until_watch_notice(client: &mut Api, expected: &str) {
    client.event_matching(expected, |event| {
        matches!(&event.event, Some(api::event::Event::Logged(logged))
            if logged.entry.as_ref().and_then(|entry| entry.what.as_ref()).is_some_and(|what|
                matches!(what, api::entry::What::Post(post) if post.body == expected
                    && post.to == ["@human"] && post.via_plugin.as_deref() == Some("watch"))))
    });
}

#[test]
fn a_watch_fires_when_a_real_child_exits() {
    let daemon = Daemon::start_detecting();
    let mut client = daemon.api();
    client.subscribe(&[api::Topic::Messages]);
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .expect("start a child held by its input pipe");
    let pid = child.id().to_string();
    let added = watch(&mut client, daemon.root(), &["add", "--pid", &pid, "--notify", "--forever"]);
    let id = added.stdout.split_whitespace().next().unwrap();
    let state = watch(&mut client, daemon.root(), &["show", id]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(state.json.as_deref().unwrap()).unwrap()["state"],
        "armed"
    );

    assert!(child.wait().unwrap().success());
    until_watch_notice(&mut client, &format!("watch {id} matched PID {pid} exit"));
}

#[test]
fn file_appearance_and_modification_run_the_action_once_with_its_argv() {
    let daemon = Daemon::start_held();
    let directory = daemon.root().canonicalize().unwrap();
    let mut client = daemon.api();
    client.subscribe(&[api::Topic::Messages]);
    fs::write(directory.join("changed"), "old").unwrap();
    let argument = "private-action-argument with spaces";
    let added = watch(
        &mut client,
        &directory,
        &[
            "add",
            "--file",
            "./created",
            "--file",
            "changed",
            "--forever",
            "--",
            "/bin/sh",
            "-c",
            "printf '%s\\n' \"$PWD\" \"$ZENO_WATCH_ID\" \"$ZENO_WATCH_EVENT\" \"$1\" >> marker\nexit 7",
            "watch-action",
            argument,
        ],
    );
    let id = added.stdout.split_whitespace().next().unwrap();
    let marker = directory.join("marker");
    fs::write(directory.join("created"), "new").unwrap();
    daemon.advance(Duration::from_secs(2));
    assert!(!marker.exists());
    let state = watch(&mut client, &directory, &["show", id]);
    assert!(!state.json.unwrap().contains(argument));

    fs::write(directory.join("changed"), "different size").unwrap();
    daemon.advance(Duration::from_secs(2));
    until_watch_notice(&mut client, &format!("watch {id} action exited with status 7"));
    daemon.advance(Duration::from_secs(4));
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        format!("{}\n{id}\nmatched\n{argument}\n", directory.display()),
    );
    assert!(!fs::read_to_string(daemon.root().join("daemon.log")).unwrap().contains(argument));
}

/// A daemon that stops closes every pane and brings them all back, which is not a close to a
/// watch on one, even a watch that fails when its pane closes.
#[test]
fn a_watch_on_a_pane_outlasts_the_daemon_restarting() {
    let hold = std::env::temp_dir().join(format!("zeno-watch-stop-{}", std::process::id()));
    fs::write(&hold, "").unwrap();
    let mut daemon = Daemon::start_held_with(&[("ZENO_DAEMON_STOP_HOLD", hold.to_str().unwrap())]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut client = daemon.api();
    let on_pane =
        ["add", "--pane", "p1", "--until", "working", "--detached", "--forever", "--notify"];
    let root = daemon.root().to_path_buf();
    let id = |added: api::PluginActionOutcome| {
        added.stdout.split_whitespace().next().expect("the watch's id").to_string()
    };
    let lasting = id(watch(&mut client, &root, &on_pane));
    let closing = id(watch(&mut client, &root, &[&on_pane[..], &["--fail-on-close"]].concat()));
    let state = |client: &mut Api, id: &str| {
        let shown = watch(client, &root, &["show", id]).json.expect("the watch as JSON");
        let shown: serde_json::Value = serde_json::from_str(&shown).expect("the watch is JSON");
        shown["state"].as_str().expect("a watch has a state").to_string()
    };

    // Held with its panes closed until its plugins have heard all they are going to.
    let stop = session(proto::session_request::Request::Stop(proto::session_request::Stop {}));
    expect(&mut control, stop, proto::Outcome::Done);
    daemon.settle();
    fs::remove_file(&hold).unwrap();
    daemon.wait_for_exit();
    daemon.restart();
    until_restored(&mut daemon.connect(), 1);

    let mut client = daemon.api();
    assert_eq!(state(&mut client, &lasting), "armed");
    assert_eq!(state(&mut client, &closing), "armed");

    expect(&mut daemon.connect(), close_request("p1"), proto::Outcome::Done);
    daemon.settle();
    assert_eq!(state(&mut client, &closing), "failed");
    assert_eq!(state(&mut client, &lasting), "armed", "its pane can still be reopened");
}
