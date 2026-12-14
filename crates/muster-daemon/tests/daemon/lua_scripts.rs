//! Lua a request gives the daemon (`docs/lua-plugins.md`, section 5.3): a chunk run once, which
//! answers with what it printed and returned, and an ephemeral plugin, which runs until it is
//! stopped, its pane closes for good, its time passes or the daemon is replaced.

use std::time::Duration;

use proto::pane_request;
use proto::session_request::{
    DisablePlugin, ListPlugins, Request as S, RunLua, SetPlugins, StopPlugin, WatchLua,
};
use serde_json::Value;

use crate::support::*;

fn bare() -> Daemon {
    Daemon::start_with_plugins(env!("CARGO_BIN_EXE_muster-daemon"), &[])
}

fn run_lua(source: &str) -> RunLua {
    RunLua { source: source.to_string(), chunk_name: "script".to_string(), ..RunLua::default() }
}

fn ran(answer: proto::Answer) -> proto::PluginActionOutcome {
    match answer.detail {
        Some(proto::answer::Detail::LuaRan(outcome)) => outcome,
        other => panic!("expected what a script ran to, got {other:?}: {}", answer.reason),
    }
}

fn run(control: &mut Control, source: &str) -> proto::PluginActionOutcome {
    ran(control.ask(session(S::RunLua(run_lua(source)))).answer)
}

fn listed(control: &mut Control) -> Vec<proto::PluginReport> {
    match expect(control, session(S::ListPlugins(ListPlugins {})), proto::Outcome::Done)
        .answer
        .detail
    {
        Some(proto::answer::Detail::Plugins(plugins)) => plugins.plugins,
        other => panic!("answered with {other:?} rather than the plugins"),
    }
}

fn names(control: &mut Control) -> Vec<String> {
    listed(control).into_iter().map(|report| report.name).collect()
}

const WATCHING: &str = r#"muster.on("pane.opened", function() end)"#;

fn watch(name: &str, owner_pane: Option<&str>, ttl_ms: Option<u64>) -> proto::request::Service {
    session(S::WatchLua(WatchLua {
        name: name.to_string(),
        source: WATCHING.to_string(),
        owner_pane: owner_pane.map(str::to_string),
        ttl_ms,
    }))
}

fn watched(control: &mut Control, request: proto::request::Service) -> proto::PluginReport {
    match expect(control, request, proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::PluginStatus(report)) => report,
        other => panic!("answered with {other:?} rather than the plugin's report"),
    }
}

/// Writes its pid, ignores a polite end and outlasts any test.
fn long_script(daemon: &Daemon) -> String {
    let home = daemon.root().join("home");
    std::fs::write(
        home.join("long"),
        "trap '' TERM\nprintf '%s\\n' \"$$\" > child.pid\n/bin/sleep 30 &\nwait\n",
    )
    .unwrap();
    r#"print("started")
local home = muster.machine.home
return muster.exec({"/bin/sh", home .. "/long"}, {cwd = home})"#
        .to_string()
}

fn child_pid(daemon: &Daemon) -> i32 {
    until_some("the script's subprocess to start", || {
        let bytes = std::fs::read_to_string(daemon.root().join("home/child.pid")).ok()?;
        bytes.trim().parse::<i32>().ok().filter(|pid| *pid > 1)
    })
}

fn reaped(pid: i32) {
    until_some("the script's subprocess to be reaped", || {
        // SAFETY: signal zero only checks whether the fixture's PID exists.
        let gone = unsafe { libc::kill(pid, 0) } == -1;
        gone.then_some(())
    });
}

#[test]
fn a_script_answers_with_what_it_printed_and_returned_and_leaves_no_plugin() {
    let daemon = bare();
    let mut control = daemon.connect();
    make(&mut control, create("work", in_new_tab("t")));

    let outcome = run(
        &mut control,
        r#"print("counting")
local ids = {}
for _, pane in ipairs(muster.panes()) do ids[#ids + 1] = pane.pane end
return { panes = ids }"#,
    );
    assert_eq!(outcome.exit, 0, "{outcome:?}");
    assert_eq!(outcome.stdout, "counting\n");
    let returned: Value = serde_json::from_str(outcome.json.as_deref().unwrap()).unwrap();
    assert_eq!(returned, serde_json::json!({ "panes": ["work"] }));
    assert!(names(&mut control).is_empty(), "a script's plugin is listed");

    let failed = run(&mut control, "local x = nil\nreturn x.field");
    assert_eq!(failed.exit, 1, "{failed:?}");
    assert!(failed.stderr.contains("script:2:"), "{}", failed.stderr);

    let registering = run(&mut control, r#"muster.on("pane.opened", function() end)"#);
    assert_eq!(registering.exit, 1, "a script registered a listener: {registering:?}");
}

#[test]
fn a_script_waits_on_exec_while_the_daemon_answers_others() {
    let daemon = bare();
    let mut control = daemon.connect();
    let outcome = run(&mut control, r#"return muster.exec({"/bin/echo", "hello"}).stdout"#);
    assert_eq!(outcome.exit, 0, "{outcome:?}");
    assert_eq!(outcome.json.as_deref(), Some("\"hello\\n\""));

    let source = long_script(&daemon);
    let waiting = control.send(session(S::RunLua(run_lua(&source))));
    let pid = child_pid(&daemon);
    assert_eq!(run(&mut daemon.connect(), "return 1 + 1").json.as_deref(), Some("2"));
    // Its caller going away ends it, and the process it waited on.
    let _ = waiting;
    drop(control);
    reaped(pid);
}

#[test]
fn a_script_past_its_timeout_is_ended_with_its_process() {
    let daemon = bare();
    let mut control = daemon.connect();
    let source = long_script(&daemon);
    let request = control.send(session(S::RunLua(RunLua { timeout_ms: 500, ..run_lua(&source) })));
    let pid = child_pid(&daemon);
    let answer = until_some("the timed-out script's answer", || {
        match control.next_message(Duration::from_millis(50)) {
            Some(proto::control_message::Message::Answer(answer)) => Some(answer),
            _ => None,
        }
    });
    assert_eq!(answer.id, request);
    let outcome = ran(answer);
    assert_eq!(outcome.exit, proto::LUA_TIMED_OUT_EXIT, "{outcome:?}");
    assert_eq!(outcome.stdout, "started\n");
    assert!(outcome.stderr.contains("timed out"), "{}", outcome.stderr);
    reaped(pid);
    assert!(names(&mut control).is_empty(), "a timed-out script's plugin is listed");
}

#[test]
fn an_ephemeral_plugin_outlasts_a_push_and_ends_when_stopped() {
    let daemon = bare();
    let mut control = daemon.connect();
    make(&mut control, create("work", in_new_tab("t")));

    let report = watched(&mut control, watch("watcher", Some("work"), None));
    assert_eq!(report.source(), proto::PluginSourceKind::Ephemeral);
    assert_eq!(report.health(), proto::PluginHealth::Running);
    assert_eq!(report.owner_pane, "work");
    assert_eq!(report.expires_at_ms, None);
    assert_eq!(report.listeners, 1);

    let again = expect(&mut control, watch("watcher", None, None), proto::Outcome::Refused);
    assert!(again.answer.reason.contains("already here"), "{}", again.answer.reason);
    let unknown =
        expect(&mut control, watch("other", Some("nowhere"), None), proto::Outcome::Refused);
    assert!(unknown.answer.reason.contains("No pane nowhere"), "{}", unknown.answer.reason);

    expect(&mut control, session(S::SetPlugins(SetPlugins::default())), proto::Outcome::Done);
    assert_eq!(names(&mut control), ["watcher"], "a push ended an ephemeral plugin");

    let off = session(S::DisablePlugin(DisablePlugin { name: "watcher".into(), all_user: false }));
    let refused = expect(&mut control, off, proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("muster plugin stop watcher"), "{:?}", refused.answer);

    let stop = |name: &str, all_ephemeral: bool| {
        session(S::StopPlugin(StopPlugin { name: name.to_string(), all_ephemeral }))
    };
    expect(&mut control, stop("missing", false), proto::Outcome::NotThere);
    expect(&mut control, stop("watcher", false), proto::Outcome::Done);
    assert!(names(&mut control).is_empty());

    watched(&mut control, watch("one", None, None));
    watched(&mut control, watch("two", None, None));
    expect(&mut control, stop("", true), proto::Outcome::Done);
    assert!(names(&mut control).is_empty());
}

#[test]
fn an_ephemeral_plugin_ends_with_its_pane_and_at_its_time() {
    let daemon = bare();
    let mut control = daemon.connect();
    // It waits for a line, so it is open while the plugin loads.
    let ending = pane_request::Create {
        command: Some("read line; exit 4".into()),
        ..create("ending", in_new_tab("t1"))
    };
    make(&mut control, ending);
    watched(&mut control, watch("tied", Some("ending"), None));
    let timed = watched(&mut control, watch("timed", None, Some(300)));
    assert!(timed.expires_at_ms.is_some(), "{timed:?}");

    until_some("the timed plugin to end", || (names(&mut control) == ["tied"]).then_some(()));
    // It exited, so no reopen can bring it back.
    daemon.type_into("ending", "go");
    until_some("the pane's plugin to end", || names(&mut control).is_empty().then_some(()));
}

#[test]
fn a_handoff_carries_no_ephemeral_plugin() {
    let mut daemon = bare();
    let mut control = daemon.connect();
    watched(&mut control, watch("watcher", None, None));
    drop(control);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    assert!(names(&mut daemon.connect()).is_empty(), "the new daemon runs an ephemeral plugin");
}

#[test]
fn an_ephemeral_plugin_tied_to_a_far_pane_survives_close_reopen_and_link_drop_until_forgotten() {
    use crate::linked::{cut, link, link_named};

    let near = bare();
    let far = bare();
    let mut near_control = near.connect();
    let mut far_control = far.connect();
    let mut near_log = following(&near);
    let mut far_log = following(&far);
    let holding = link(&near, &far, &mut near_log, 1);

    make(&mut far_control, create("work", in_new_tab("t1")));
    until_some("work mirrored on near", || {
        let subscribed = near.api().subscribe(&[api::Topic::Panes]);
        subscribed.snapshot().panes.iter().any(|pane| pane.pane == "work").then_some(())
    });
    watched(&mut near_control, watch("far_watch", Some("work"), None));

    // Closing a reopenable far pane must not end its watcher.
    expect(
        &mut far_control,
        pane(pane_request::Request::Close(pane_request::Close {
            pane: "work".into(),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
    until_some("work closed on near", || {
        let subscribed = near.api().subscribe(&[api::Topic::Panes]);
        subscribed.snapshot().panes.iter().all(|pane| pane.pane != "work").then_some(())
    });
    assert_eq!(names(&mut near_control), ["far_watch"], "reopenable close ended far watcher");

    // Reopening the far pane keeps the same watcher running.
    crate::reopen::reopened(&mut far_control, "work", "t1");
    until_some("work reopened on near", || {
        let subscribed = near.api().subscribe(&[api::Topic::Panes]);
        subscribed.snapshot().panes.iter().any(|pane| pane.pane == "work").then_some(())
    });
    assert_eq!(names(&mut near_control), ["far_watch"]);

    // Close again, then drop the link while closed and reconnect under a new machine name:
    // the watcher must stay alive while disconnected and once reconnected while still reopenable.
    expect(
        &mut far_control,
        pane(pane_request::Request::Close(pane_request::Close {
            pane: "work".into(),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
    until_some("work closed a second time on near", || {
        let subscribed = near.api().subscribe(&[api::Topic::Panes]);
        subscribed.snapshot().panes.iter().all(|pane| pane.pane != "work").then_some(())
    });
    cut(holding, &mut near_log, &mut far_log, 1);
    assert_eq!(names(&mut near_control), ["far_watch"], "link drop ended watcher on closed pane");

    let holding = link_named(&near, far.socket_path(), "far-renamed", &mut near_log, 2);
    // Wait for near to catch up on the renamed link by creating a sentinel pane on far.
    make(&mut far_control, create("seen", in_new_tab("t2")));
    until_some("seen mirrored on near after renamed reconnect", || {
        let subscribed = near.api().subscribe(&[api::Topic::Panes]);
        subscribed.snapshot().panes.iter().any(|pane| pane.pane == "seen").then_some(())
    });
    assert_eq!(names(&mut near_control), ["far_watch"], "renamed reconnect ended watcher");

    // Drop the link again, reopen `work` on far and let its shell exit (non-reopenable ->
    // forgotten) while disconnected. Reconnecting must forget `work` and end the watcher.
    cut(holding, &mut near_log, &mut far_log, 2);
    crate::reopen::reopened(&mut far_control, "work", "t1");
    far.type_into("work", "exit 0");
    until_some("work exited on far", || {
        snapshot(&mut far_control).panes.iter().all(|pane| pane.pane != "work").then_some(())
    });
    let _holding = link_named(&near, far.socket_path(), "far-renamed", &mut near_log, 3);
    until_some("far watcher ends once reconnect reports work forgotten", || {
        names(&mut near_control).is_empty().then_some(())
    });
}
