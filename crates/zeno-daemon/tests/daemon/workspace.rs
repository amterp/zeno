//! What a workstation's windows hold, as the daemon that owns it keeps it: who keeps one, what
//! a change tells subscribers, and what survives a restart and a handoff.

use proto::session_request::Request as S;
use proto::workspace_request::{self, Ask};
use proto::workspace_snapshot as wire;

use crate::support::*;

/// A daemon an app has given its SSH configuration to, naming no machine: a workstation's.
pub(crate) fn workstation() -> Daemon {
    workstation_with(&[])
}

fn workstation_with(environment: &[(&str, &str)]) -> Daemon {
    let daemon = daemon_with(environment);
    configure(&mut daemon.connect());
    daemon
}

/// Links `remote` to the workstation `local`, returning once both ends have the link up. The
/// remote daemon can introduce itself before it registers the workstation link, and refuses a
/// workspace verb asked of it in between.
pub(crate) fn link_to_workstation(
    local: &Daemon,
    remote: &Daemon,
    near_log: &mut Control,
) -> Control {
    let mut far_log = following(remote);
    let link = crate::linked::link(local, remote, near_log, 1);
    crate::linked::wait_for_links(&mut far_log, 1);
    link
}

fn configure(control: &mut Control) {
    let links = S::SetMachineLinks(proto::SetMachineLinks::default());
    expect(control, session(links), proto::Outcome::Done);
}

pub(crate) fn asking(ask: Ask) -> proto::request::Service {
    asking_against(None, ask)
}

fn asking_against(base_rev: Option<u64>, ask: Ask) -> proto::request::Service {
    session(S::Workspace(proto::WorkspaceRequest { base_rev, ask: Some(ask) }))
}

pub(crate) fn carried(asked: &Asked) -> proto::WorkspaceSnapshot {
    match &asked.answer.detail {
        Some(proto::answer::Detail::Workspace(workspace)) => workspace.clone(),
        other => panic!("the answer carries no workspace: {other:?}"),
    }
}

pub(crate) fn get(control: &mut Control) -> proto::WorkspaceSnapshot {
    carried(&expect(control, asking(Ask::Get(workspace_request::Get {})), proto::Outcome::Done))
}

fn tab(id: &str) -> wire::Tab {
    wire::Tab {
        id: id.to_string(),
        regions: vec![wire::Region {
            daemon: "local".to_string(),
            weight: None,
            pane: Some(format!("pane-of-{id}")),
            keyboard: true,
        }],
    }
}

pub(crate) fn window(name: &str, tabs: &[&str]) -> wire::Window {
    wire::Window {
        window_id: name.to_string(),
        title: None,
        tabs: tabs.iter().map(|id| tab(id)).collect(),
        active_tab: tabs.first().map(ToString::to_string),
        presentation: Some(wire::Presentation {
            sidebar: true,
            sidebar_width_points: 200.0,
            frame: Some(wire::Frame {
                x_points: 40.0,
                y_points: 60.0,
                width_points: 1400.0,
                height_points: 900.0,
            }),
            ..wire::Presentation::default()
        }),
        display_id: Some("display-1".to_string()),
        last_focused_at_ms: 0,
        floating: Vec::new(),
        open: true,
        focused_float: None,
    }
}

pub(crate) fn put(control: &mut Control, name: &str, tabs: &[&str]) -> proto::WorkspaceSnapshot {
    let put = Ask::PutWindow(workspace_request::PutWindow { window: Some(window(name, tabs)) });
    carried(&expect(control, asking(put), proto::Outcome::Done))
}

fn display() -> wire::Display {
    let frame =
        wire::Frame { x_points: 0.0, y_points: 0.0, width_points: 1728.0, height_points: 1117.0 };
    wire::Display {
        display_id: "display-1".to_string(),
        name: "Built-in Retina Display".to_string(),
        frame: Some(frame),
        visible_frame: Some(wire::Frame { y_points: 38.0, height_points: 1079.0, ..frame }),
        scale: 2.0,
        primary: true,
    }
}

fn report_displays(control: &mut Control) -> proto::WorkspaceSnapshot {
    let report =
        Ask::ReportDisplays(workspace_request::ReportDisplays { displays: vec![display()] });
    carried(&expect(control, asking(report), proto::Outcome::Done))
}

fn tabs_of(workspace: &proto::WorkspaceSnapshot, name: &str) -> Vec<String> {
    let window = workspace.windows.iter().find(|window| window.window_id == name);
    window.expect("the window").tabs.iter().map(|tab| tab.id.clone()).collect()
}

fn workspace_events(events: &[proto::Event]) -> Vec<u64> {
    events
        .iter()
        .filter_map(|event| match &event.event {
            Some(proto::event::Event::WorkspaceChanged(changed)) => {
                Some(changed.workspace.as_ref().expect("a workspace").workspace_rev)
            }
            _ => None,
        })
        .collect()
}

pub(crate) fn eval(control: &mut Control, source: &str) -> serde_json::Value {
    let asked = session(S::RunLua(proto::session_request::RunLua {
        source: source.to_string(),
        ..Default::default()
    }));
    let answer = control.ask(asked).answer;
    let Some(proto::answer::Detail::LuaRan(went)) = answer.detail else {
        panic!("Lua returned {answer:?}");
    };
    assert_eq!(went.exit, 0, "{went:?}");
    serde_json::from_str(went.json.as_deref().expect("a value returned by Lua")).unwrap()
}

#[test]
fn lua_reads_windows_tabs_displays_and_the_keyboard_from_the_workspace() {
    let local = workstation();
    let mut control = local.connect();
    make(&mut control, create("pane-of-t1", in_new_tab("t1")));
    let remote = daemon();
    let mut remote_control = remote.connect();
    make(&mut remote_control, create("pane-of-t2", in_new_tab("t2")));
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let mut logging = following(&local);
    let _link = crate::linked::link(&local, &remote, &mut logging, 1);
    events.event_matching("the workspace's linked pane", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "pane-of-t2"))
    });
    let mut first = window("window-1", &["t1", "t2"]);
    first.tabs[1].regions[0].daemon = "far".into();
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(first) })),
        proto::Outcome::Done,
    );
    let mut closed = window("window-2", &["t3"]);
    closed.open = false;
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(closed) })),
        proto::Outcome::Done,
    );
    report_displays(&mut control);
    expect(
        &mut control,
        asking(Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-1".into() })),
        proto::Outcome::Done,
    );

    assert_eq!(
        eval(
            &mut control,
            r"
local focused = zeno.window.focused()
local tabs = zeno.tabs()
local closed = zeno.windows()[2]
local display = zeno.displays()[1]
return {
  window = focused.id, frame = focused.frame, tab = zeno.tab.active().id,
  pane = zeno.pane.focused().pane, tabs = {tabs[1].id, tabs[2].id},
  closed = {closed.id, closed.open, zeno.tabs(closed.id)[1].window},
  display = {display.id, display.scale, display.primary, display.visible_frame.y}
}
",
        ),
        serde_json::json!({
            "window": "window-1", "frame": {"x": 40.0, "y": 60.0, "w": 1400.0, "h": 900.0},
            "tab": "t1", "pane": "pane-of-t1", "tabs": ["t1", "t2"],
            "closed": ["window-2", false, "window-2"], "display": ["display-1", 2.0, true, 38.0],
        }),
    );
    expect(
        &mut control,
        asking(Ask::ShowTab(workspace_request::ShowTab {
            window_id: "window-1".into(),
            tab: "t2".into(),
        })),
        proto::Outcome::Done,
    );
    assert_eq!(
        eval(&mut control, "return zeno.pane.focused().pane"),
        serde_json::json!("pane-of-t2")
    );
    assert_eq!(
        eval(
            &mut remote_control,
            "return {#zeno.windows(), #zeno.tabs(), #zeno.displays(), zeno.pane.focused() == nil}",
        ),
        serde_json::json!([0, 0, 0, true])
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "stages local and linked tab and window floats and checks both sides"
)]
fn lua_reads_tab_and_window_floats_on_local_and_linked_daemons() {
    let local = workstation();
    let mut control = local.connect();
    let local_identity = get(&mut control).daemon_identity;
    make(&mut control, create("local-tiled", in_new_tab("t1")));
    make(&mut control, create("local-tab-float", beside("local-tiled", proto::Side::Right)));
    expect(
        &mut control,
        pane(proto::pane_request::Request::SetFloating(proto::pane_request::SetFloating {
            pane: "local-tab-float".into(),
            tab: Some("t1".into()),
            change: Some(proto::pane_request::set_floating::Change::Float(proto::FloatingBounds {
                x_fraction: 0.125,
                y_fraction: 0.25,
                width_fraction: 0.5,
                height_fraction: 0.5,
            })),
        })),
        proto::Outcome::Done,
    );
    make(&mut control, create("local-win-float", in_new_tab("t-wf-local")));

    let remote = daemon();
    let mut remote_control = remote.connect();
    make(&mut remote_control, create("far-tiled", in_new_tab("t2")));
    make(&mut remote_control, create("far-tab-float", beside("far-tiled", proto::Side::Right)));
    expect(
        &mut remote_control,
        pane(proto::pane_request::Request::SetFloating(proto::pane_request::SetFloating {
            pane: "far-tab-float".into(),
            tab: Some("t2".into()),
            change: Some(proto::pane_request::set_floating::Change::Float(proto::FloatingBounds {
                x_fraction: 0.25,
                y_fraction: 0.125,
                width_fraction: 0.5,
                height_fraction: 0.75,
            })),
        })),
        proto::Outcome::Done,
    );
    expect(
        &mut remote_control,
        pane(proto::pane_request::Request::SetFloating(proto::pane_request::SetFloating {
            pane: "far-tab-float".into(),
            tab: Some("t2".into()),
            change: Some(proto::pane_request::set_floating::Change::Minimized(true)),
        })),
        proto::Outcome::Done,
    );
    make(&mut remote_control, create("far-win-float", in_new_tab("t-wf-far")));

    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let mut logging = following(&local);
    let _link = crate::linked::link(&local, &remote, &mut logging, 1);
    events.event_matching("remote panes linked", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "far-win-float"))
    });

    let mut first = window("window-1", &["t1", "t2"]);
    first.tabs[0].regions[0].pane = Some("local-tiled".into());
    first.tabs[1].regions[0].daemon = "far".into();
    first.tabs[1].regions[0].pane = Some("far-tiled".into());
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(first) })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        asking(Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-1".into() })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        asking(Ask::PutFloat(workspace_request::PutFloat {
            window_id: "window-1".into(),
            daemon: "far".into(),
            pane_id: "far-win-float".into(),
            bounds: Some(proto::FloatingBounds {
                x_fraction: 0.25,
                y_fraction: 0.25,
                width_fraction: 0.5,
                height_fraction: 0.5,
            }),
            minimized: true,
            above_rev: 0,
        })),
        proto::Outcome::Done,
    );
    expect(
        &mut remote_control,
        session(S::WindowFloat(proto::WindowFloatRequest {
            ask: Some(proto::window_float_request::Ask::Float(
                proto::window_float_request::Float {
                    pane: "far-win-float".into(),
                    workstation_daemon: local_identity,
                    window_id: "window-1".into(),
                    rev: 1,
                },
            )),
        })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        asking(Ask::PutFloat(workspace_request::PutFloat {
            window_id: "window-1".into(),
            daemon: "local".into(),
            pane_id: "local-win-float".into(),
            bounds: Some(proto::FloatingBounds {
                x_fraction: 0.125,
                y_fraction: 0.125,
                width_fraction: 0.75,
                height_fraction: 0.75,
            }),
            minimized: false,
            above_rev: 0,
        })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        asking(Ask::SetFocusedFloat(workspace_request::SetFocusedFloat {
            window_id: "window-1".into(),
            pane_id: Some("local-win-float".into()),
        })),
        proto::Outcome::Done,
    );

    // Wait until linked tab metadata for t2 has arrived on the workstation.
    let mut workstation_seen = serde_json::Value::Null;
    for _ in 0..40 {
        workstation_seen = eval(
            &mut control,
            r"
local win = zeno.window.focused()
return {
  win_floats = win.floating,
  local_tab = zeno.pane('local-tab-float').floating,
  far_tab = zeno.pane('far-tab-float').floating,
  local_win = zeno.pane('local-win-float').floating,
  far_win = zeno.pane('far-win-float').floating,
  tiled_nil = zeno.pane('local-tiled').floating == nil,
  focused = zeno.pane.focused() and zeno.pane.focused().pane or nil,
}
",
        );
        if !workstation_seen["far_tab"].is_null() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(
        workstation_seen,
        serde_json::json!({
            "win_floats": [
                {
                    "pane": "far-win-float",
                    "daemon": "far",
                    "rect": { "x": 0.25, "y": 0.25, "w": 0.5, "h": 0.5 },
                    "minimized": true,
                    "order": 0
                },
                {
                    "pane": "local-win-float",
                    "daemon": "local",
                    "rect": { "x": 0.125, "y": 0.125, "w": 0.75, "h": 0.75 },
                    "minimized": false,
                    "order": 1
                }
            ],
            "local_tab": {
                "scope": "tab",
                "window": "window-1",
                "tab": "t1",
                "rect": { "x": 0.125, "y": 0.25, "w": 0.5, "h": 0.5 },
                "minimized": false,
                "order": 0
            },
            "far_tab": {
                "scope": "tab",
                "window": "window-1",
                "tab": "t2",
                "rect": { "x": 0.25, "y": 0.125, "w": 0.5, "h": 0.75 },
                "minimized": true,
                "order": 0
            },
            "local_win": {
                "scope": "window",
                "window": "window-1",
                "rect": { "x": 0.125, "y": 0.125, "w": 0.75, "h": 0.75 },
                "minimized": false,
                "order": 1
            },
            "far_win": {
                "scope": "window",
                "window": "window-1",
                "rect": { "x": 0.25, "y": 0.25, "w": 0.5, "h": 0.5 },
                "minimized": true,
                "order": 0
            },
            "tiled_nil": true,
            "focused": "local-win-float"
        }),
    );

    assert_eq!(
        eval(
            &mut remote_control,
            r"
return {
  far_tab = zeno.pane('far-tab-float').floating,
  far_win = zeno.pane('far-win-float').floating,
  tiled_nil = zeno.pane('far-tiled').floating == nil,
}
",
        ),
        serde_json::json!({
            "far_tab": {
                "scope": "tab",
                "tab": "t2",
                "rect": { "x": 0.25, "y": 0.125, "w": 0.5, "h": 0.75 },
                "minimized": true,
                "order": 0
            },
            "far_win": {
                "scope": "window",
                "window": "window-1"
            },
            "tiled_nil": true
        }),
    );
}

const WATCH_WORKSPACE: &str = r#"
zeno.on({
  "window.opened", "window.closed", "window.focused", "window.frame_changed",
  "tab.opened", "tab.closed", "tab.focused", "tab.reordered",
  "pane.focused", "displays.changed"
}, function(ev)
  zeno.log.info("workspace_observed", {
    kind = ev.kind, window = ev.window or "", tab = ev.tab or "", pane = ev.pane or "",
    tabs = ev.tabs and table.concat(ev.tabs, ",") or "",
  })
end)
"#;

fn observed(control: &mut Control) -> Vec<serde_json::Value> {
    let asked = session(S::ReadPluginLog(proto::session_request::ReadPluginLog {
        name: "workspace_fixture".into(),
        last: 100,
        ..Default::default()
    }));
    let answer = expect(control, asked, proto::Outcome::Done).answer;
    let Some(proto::answer::Detail::PluginLog(log)) = answer.detail else {
        panic!("the fixture's log returned {:?}", answer.detail);
    };
    let records: Vec<_> = log
        .lines
        .iter()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|line| line["event"] == "plugin.workspace_fixture.workspace_observed")
        .collect();
    assert!(!records.is_empty(), "the fixture logged {:?}", log.lines);
    records
}

#[test]
fn lua_observes_workspace_changes_once_even_when_the_shell_echoes_focus() {
    let files = [
        ("plugin.toml", "name = 'workspace_fixture'\nversion = '1.0.0'\napi = '0.5'"),
        ("init.lua", WATCH_WORKSPACE),
    ];
    let daemon = Daemon::start_with_plugins(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("workspace_fixture", &files)],
    );
    let mut control = daemon.connect();
    plugins_settled(&mut control, "workspace_fixture");
    configure(&mut control);
    make(&mut control, create("pane-of-t1", in_new_tab("t1")));
    make(&mut control, create("pane-of-t2", in_new_tab("t2")));
    put(&mut control, "window-1", &["t1", "t2"]);
    put(&mut control, "window-2", &["t3"]);

    let focus =
        asking(Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-1".into() }));
    expect(&mut control, focus.clone(), proto::Outcome::Done);
    let echoed = control.ask(focus).answer;
    assert!(matches!(echoed.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo));
    let shown = asking(Ask::ShowTab(workspace_request::ShowTab {
        window_id: "window-1".into(),
        tab: "t2".into(),
    }));
    expect(&mut control, shown.clone(), proto::Outcome::Done);
    expect(&mut control, shown, proto::Outcome::AlreadySo);

    for ask in [
        Ask::MoveTab(workspace_request::MoveTab {
            tab: "t2".into(),
            window_id: "window-1".into(),
            before: Some("t1".into()),
        }),
        Ask::MoveTab(workspace_request::MoveTab {
            tab: "t1".into(),
            window_id: "window-2".into(),
            before: Some("t3".into()),
        }),
        Ask::DropTabs(workspace_request::DropTabs { tabs: vec!["t1".into()] }),
        Ask::SetOpen(workspace_request::SetOpen { window_id: "window-2".into(), open: false }),
    ] {
        expect(&mut control, asking(ask), proto::Outcome::Done);
    }
    report_displays(&mut control);
    plugins_settled(&mut control, "workspace_fixture");
    let records = observed(&mut control);
    let fields = |kind: &str, field: &str| -> Vec<String> {
        records
            .iter()
            .filter(|record| record["kind"] == kind)
            .map(|record| record[field].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(fields("window.opened", "window"), ["window-1", "window-2"]);
    assert_eq!(fields("displays.changed", "kind"), ["displays.changed"]);
    assert_eq!(fields("window.frame_changed", "window"), ["window-1", "window-2"]);
    assert_eq!(fields("window.closed", "window"), ["window-2"]);
    assert_eq!(fields("tab.opened", "tab"), ["t1", "t2", "t3"]);
    assert_eq!(fields("tab.closed", "tab"), ["t1"]);
    assert_eq!(fields("tab.reordered", "tabs"), ["t2,t1", "t1,t3"]);
    assert_eq!(fields("tab.focused", "tab"), ["t1", "t3", "t2"]);
    assert_eq!(fields("window.focused", "window"), ["window-1"]);
    assert_eq!(fields("pane.focused", "pane"), ["pane-of-t1", "pane-of-t2"]);
}

#[test]
fn a_daemon_no_app_configured_keeps_no_workspace() {
    let daemon = daemon();
    let mut control = daemon.connect();

    let refused =
        expect(&mut control, asking(Ask::Get(workspace_request::Get {})), proto::Outcome::Refused);

    assert!(refused.answer.reason.contains("keeps no workspace"), "{}", refused.answer.reason);
    assert_eq!(refused.answer.detail, None);
    assert_eq!(snapshot(&mut control).workspace, None);
    let put =
        Ask::PutWindow(workspace_request::PutWindow { window: Some(window("window-1", &[])) });
    expect(&mut control, asking(put), proto::Outcome::Refused);
    assert!(!daemon.socket_path().with_extension("workspace.json").exists());
}

#[test]
fn a_workstation_with_no_ssh_machines_keeps_a_workspace() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let mut watcher = daemon.connect();
    expect(&mut watcher, subscribe_request(), proto::Outcome::Done);

    configure(&mut control);

    // Becoming the workstation's daemon is news to whoever was already listening.
    let heard = events_until(&mut watcher, "the workspace appears", |events| {
        !workspace_events(events).is_empty()
    });
    assert_eq!(workspace_events(&heard), [0]);
    let held = get(&mut control);
    assert!(!held.daemon_identity.is_empty(), "a workspace says whose it is");
    let empty = proto::WorkspaceSnapshot {
        daemon_identity: held.daemon_identity.clone(),
        ..Default::default()
    };
    assert_eq!(held, empty);
    assert_eq!(snapshot(&mut control).workspace, Some(empty));
}

#[test]
fn each_change_tells_subscribers_the_workspace_whole_at_a_rising_revision() {
    let daemon = workstation();
    let mut control = daemon.connect();
    let mut watcher = daemon.connect();
    expect(&mut watcher, subscribe_request(), proto::Outcome::Done);

    put(&mut control, "window-1", &["a", "b"]);
    put(&mut control, "window-2", &["c"]);
    let focus =
        Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-2".to_string() });
    let focused = carried(&expect(&mut control, asking(focus), proto::Outcome::Done));

    let heard =
        events_until(&mut watcher, "three changes", |events| workspace_events(events).len() == 3);
    assert_eq!(workspace_events(&heard), [1, 2, 3]);
    let Some(proto::event::Event::WorkspaceChanged(last)) = &heard.last().unwrap().event else {
        panic!("the last event is the workspace's")
    };
    assert_eq!(last.workspace.as_ref(), Some(&focused));
    assert_eq!(focused.focused_window.as_deref(), Some("window-2"));
    assert!(focused.windows[1].last_focused_at_ms > 0);
    assert_eq!(snapshot(&mut control).workspace, Some(focused));
}

#[test]
fn a_change_that_alters_nothing_says_so_and_tells_nobody() {
    let daemon = workstation();
    let mut control = daemon.connect();
    let first = put(&mut control, "window-1", &["a"]);
    let mut watcher = daemon.connect();
    expect(&mut watcher, subscribe_request(), proto::Outcome::Done);

    let again =
        Ask::PutWindow(workspace_request::PutWindow { window: Some(window("window-1", &["a"])) });
    let same = expect(&mut control, asking(again), proto::Outcome::AlreadySo);
    put(&mut control, "window-2", &[]);

    assert_eq!(carried(&same), first);
    let heard = events_until(&mut watcher, "the next change", |events| {
        !workspace_events(events).is_empty()
    });
    assert_eq!(workspace_events(&heard), [2]);
}

#[test]
fn a_tab_is_only_ever_in_one_window() {
    let daemon = workstation();
    let mut control = daemon.connect();
    put(&mut control, "window-1", &["a", "b", "c"]);

    let taken = put(&mut control, "window-2", &["b"]);
    assert_eq!(tabs_of(&taken, "window-1"), ["a", "c"]);
    assert_eq!(tabs_of(&taken, "window-2"), ["b"]);

    let moving = Ask::MoveTab(workspace_request::MoveTab {
        tab: "a".to_string(),
        window_id: "window-2".to_string(),
        before: Some("b".to_string()),
    });
    let moved = carried(&expect(&mut control, asking(moving), proto::Outcome::Done));
    assert_eq!(tabs_of(&moved, "window-1"), ["c"]);
    assert_eq!(tabs_of(&moved, "window-2"), ["a", "b"]);
    assert_eq!(moved.windows[0].active_tab.as_deref(), Some("c"));

    let claiming = Ask::ClaimUnheld(workspace_request::ClaimUnheld {
        window_id: Some("window-1".to_string()),
        tabs: vec![tab("a"), tab("z")],
    });
    let claimed = carried(&expect(&mut control, asking(claiming), proto::Outcome::Done));
    assert_eq!(tabs_of(&claimed, "window-1"), ["c", "z"]);
    assert_eq!(tabs_of(&claimed, "window-2"), ["a", "b"]);
}

#[test]
fn a_change_that_breaks_a_rule_is_refused_with_the_workspace_as_it_was() {
    let daemon = workstation();
    let mut control = daemon.connect();
    let before = put(&mut control, "window-1", &["a"]);

    let mut showing_another = window("window-1", &["a"]);
    showing_another.active_tab = Some("b".to_string());
    let put = Ask::PutWindow(workspace_request::PutWindow { window: Some(showing_another) });
    let refused = expect(&mut control, asking(put), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("does not hold"), "{}", refused.answer.reason);
    assert_eq!(carried(&refused), before);

    let nowhere =
        Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-9".to_string() });
    let absent = expect(&mut control, asking(nowhere), proto::Outcome::NotThere);
    assert_eq!(carried(&absent), before);

    let empty = Ask::PutWindow(workspace_request::PutWindow { window: None });
    expect(&mut control, asking(empty), proto::Outcome::Refused);
    assert_eq!(get(&mut control), before);
}

#[test]
fn a_request_made_against_an_older_revision_is_refused_and_shown_the_newer() {
    let daemon = workstation();
    let mut control = daemon.connect();
    put(&mut control, "window-1", &["a"]);
    let now = put(&mut control, "window-2", &["b"]);
    assert_eq!(now.workspace_rev, 2);

    let remove =
        || Ask::RemoveWindow(workspace_request::RemoveWindow { window_id: "window-2".to_string() });
    let stale = expect(&mut control, asking_against(Some(1), remove()), proto::Outcome::Refused);

    assert!(stale.answer.reason.contains("revision 2"), "{}", stale.answer.reason);
    assert_eq!(carried(&stale), now);
    let current = expect(&mut control, asking_against(Some(2), remove()), proto::Outcome::Done);
    assert_eq!(carried(&current).workspace_rev, 3);
    assert_eq!(carried(&current).windows.len(), 1);
}

#[test]
fn what_the_windows_share_is_replaced_whole() {
    let daemon = workstation();
    let mut control = daemon.connect();
    let shared = workspace_request::PutShared {
        daemons: vec![wire::Daemon {
            id: "devenv".to_string(),
            endpoint: Some(wire::daemon::Endpoint::Ssh(wire::daemon::Ssh {
                host: "devenv".to_string(),
                options: vec!["-p".to_string(), "2222".to_string()],
                socket_path: None,
            })),
        }],
        font_sizes: vec![wire::FontSize {
            daemon: "local".to_string(),
            pane: "p1".to_string(),
            offset_points: 2,
        }],
        removed: vec![wire::RemovedPane { tab: "a".to_string(), pane: "p9".to_string() }],
        departed_parts: vec![wire::DepartedPart {
            tab: "a".to_string(),
            daemon: "devenv".to_string(),
        }],
    };

    let put = expect(&mut control, asking(Ask::PutShared(shared.clone())), proto::Outcome::Done);

    let workspace = carried(&put);
    assert_eq!(workspace.daemons, shared.daemons);
    assert_eq!(workspace.font_sizes, shared.font_sizes);
    assert_eq!(workspace.removed, shared.removed);
    assert_eq!(workspace.departed_parts, shared.departed_parts);
}

#[test]
fn a_restart_brings_back_the_workspace_at_its_revision_without_its_screens() {
    let mut daemon = workstation();
    let mut control = daemon.connect();
    put(&mut control, "window-1", &["a", "b"]);
    let held = report_displays(&mut control);
    assert_eq!(held.displays, [display()]);
    drop(control);

    daemon.kill();
    daemon.restart();

    let mut control = daemon.connect();
    let back = get(&mut control);
    assert_eq!(back, proto::WorkspaceSnapshot { displays: Vec::new(), ..held });
    assert_eq!(snapshot(&mut control).workspace, Some(back));
}

#[test]
fn a_handoff_carries_the_workspace_whole_with_its_screens() {
    let mut daemon = workstation();
    let mut control = daemon.connect();
    put(&mut control, "window-1", &["a", "b"]);
    put(&mut control, "window-2", &["c"]);
    let held = report_displays(&mut control);
    drop(control);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let mut control = daemon.connect();
    assert_eq!(get(&mut control), held);
    assert_eq!(snapshot(&mut control).workspace, Some(held.clone()));
    let next = put(&mut control, "window-3", &[]);
    assert_eq!(next.workspace_rev, held.workspace_rev + 1);
}

#[test]
fn a_handoff_that_fails_leaves_the_old_daemon_changing_its_workspace() {
    // The daemon taking over ends once the old one has frozen its workspace for it.
    let fault = ("ZENO_DAEMON_HANDOFF_FAULT", "exit-before-ready");
    let mut daemon = workstation_with(&[fault]);
    let held = put(&mut daemon.connect(), "window-1", &["a"]);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);

    let mut control = daemon.connect();
    assert_eq!(get(&mut control), held);
    assert_eq!(put(&mut control, "window-2", &[]).workspace_rev, held.workspace_rev + 1);
}

fn api_get() -> api::request::Request {
    api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(api::workspace_request::Request::Get(api::workspace_request::Get {})),
    })
}

#[test]
fn the_api_of_a_daemon_no_app_configured_tells_of_no_workspace() {
    let daemon = daemon();
    let mut client = Api::connect(daemon.socket_path());

    let subscribed = client.subscribe(&[api::Topic::Workspace]);

    assert_eq!(subscribed.outcome(), api::Outcome::Done, "{}", subscribed.answer.reason);
    assert_eq!(subscribed.snapshot().workspace, None);
    let refused = client.ask(api_get());
    assert_eq!(refused.refusal(), api::Refusal::Unavailable);
    assert!(refused.answer.reason.contains("keeps no workspace"), "{}", refused.answer.reason);
}

#[test]
fn the_api_of_a_workstation_tells_of_its_workspace_and_each_change() {
    let daemon = workstation();
    let mut control = daemon.connect();
    put(&mut control, "window-1", &["a", "b"]);
    let mut client = Api::connect(daemon.socket_path());

    let subscribed = client.subscribe(&[api::Topic::Workspace]);

    let held = subscribed.snapshot().workspace.clone().expect("a workspace");
    assert_eq!(held.workspace_rev, 1);
    assert_eq!(held.windows[0].window_id, "window-1");
    let tabs: Vec<&str> = held.windows[0].tabs.iter().map(|tab| tab.id.as_str()).collect();
    assert_eq!(tabs, ["a", "b"]);
    let frame = held.windows[0].presentation.as_ref().unwrap().frame.unwrap();
    assert_eq!(frame.width_points.to_bits(), 1400.0_f64.to_bits());

    report_displays(&mut control);
    let event = client.next_event();
    let Some(api::event::Event::WorkspaceChanged(changed)) = event.event else {
        panic!("the event is not the workspace's: {event:?}")
    };
    let now = changed.workspace.expect("a workspace");
    assert_eq!(now.workspace_rev, 2);
    assert_eq!(now.displays[0].name, "Built-in Retina Display");

    let got = client.ask(api_get());
    assert_eq!(got.outcome(), api::Outcome::Done, "{}", got.answer.reason);
    assert_eq!(got.answer.detail, Some(api::answer::Detail::Workspace(now)));
}

#[test]
fn a_program_subscribed_before_the_daemon_kept_a_workspace_is_told_when_it_does() {
    let daemon = daemon();
    let mut client = Api::connect(daemon.socket_path());
    client.subscribe(&[api::Topic::Workspace]);

    configure(&mut daemon.connect());

    let event = client.next_event();
    let Some(api::event::Event::WorkspaceChanged(changed)) = event.event else {
        panic!("the event is not the workspace's: {event:?}")
    };
    assert_eq!(changed.workspace, Some(api::WorkspaceSnapshot::default()));
}

#[test]
fn a_window_is_changed_a_part_at_a_time_and_says_when_a_part_is_not_there() {
    let daemon = workstation();
    let mut control = daemon.connect();
    put(&mut control, "window-1", &["a", "b"]);
    put(&mut control, "window-2", &["c"]);

    let show = |tab: &str| {
        asking(Ask::ShowTab(workspace_request::ShowTab {
            window_id: "window-1".to_string(),
            tab: tab.to_string(),
        }))
    };
    let shown = carried(&expect(&mut control, show("b"), proto::Outcome::Done));
    assert_eq!(shown.windows[0].active_tab.as_deref(), Some("b"));
    expect(&mut control, show("b"), proto::Outcome::AlreadySo);
    expect(&mut control, show("c"), proto::Outcome::NotThere);

    let mut elsewhere = tab("a");
    elsewhere.regions[0].pane = Some("p-elsewhere".to_string());
    let put_tab = Ask::PutTab(workspace_request::PutTab { tab: Some(elsewhere.clone()) });
    let after = carried(&expect(&mut control, asking(put_tab), proto::Outcome::Done));
    assert_eq!(after.windows[0].tabs[0], elsewhere);
    assert_eq!(tabs_of(&after, "window-1"), ["a", "b"]);

    let frame =
        wire::Frame { x_points: 5.0, y_points: 6.0, width_points: 700.0, height_points: 500.0 };
    let set_frame = Ask::SetFrame(workspace_request::SetFrame {
        window_id: "window-1".to_string(),
        frame: Some(frame),
        full_screen: false,
        display_id: Some("display-2".to_string()),
    });
    expect(&mut control, asking(set_frame), proto::Outcome::Done);
    let set_presentation = Ask::SetPresentation(workspace_request::SetPresentation {
        window_id: "window-1".to_string(),
        presentation: Some(wire::Presentation::default()),
    });
    let after = carried(&expect(&mut control, asking(set_presentation), proto::Outcome::Done));
    let presentation = after.windows[0].presentation.as_ref().expect("a presentation");
    assert_eq!(presentation.frame, Some(frame), "a presentation without a frame moved the window");
    assert!(!presentation.sidebar);
    assert_eq!(after.windows[0].display_id.as_deref(), Some("display-2"));

    let close =
        Ask::SetOpen(workspace_request::SetOpen { window_id: "window-2".to_string(), open: false });
    let after = carried(&expect(&mut control, asking(close), proto::Outcome::Done));
    assert!(!after.windows[1].open);
    assert_eq!(tabs_of(&after, "window-2"), ["c"], "a closed window lost its tabs");

    let drop = Ask::DropTabs(workspace_request::DropTabs {
        tabs: vec!["b".to_string(), "c".to_string(), "gone-already".to_string()],
    });
    let after = carried(&expect(&mut control, asking(drop), proto::Outcome::Done));
    assert_eq!(tabs_of(&after, "window-1"), ["a"]);
    assert_eq!(after.windows[0].active_tab.as_deref(), Some("a"));
    assert!(tabs_of(&after, "window-2").is_empty());
}

pub(crate) fn workspace_verb(
    client: &mut Api,
    operation: &str,
    verb: api::workspace_request::change::Request,
) -> ApiAsked {
    client.ask(api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(api::workspace_request::Request::Change(api::workspace_request::Change {
            guards: Some(api::Guards { operation: Some(operation.into()), ..Default::default() }),
            request: Some(verb),
        })),
    }))
}

/// Why the workstation will not forget a closed window that holds only `tab`.
pub(crate) fn refused_to_forget(daemon: &Daemon, control: &mut Control, tab: &str) -> String {
    use api::workspace_request::{WindowTarget, change::Request as Verb};

    configure(control);
    put(control, "window-1", &[]);
    let closed = wire::Window { open: false, ..window("window-2", &[tab]) };
    let ask = Ask::PutWindow(workspace_request::PutWindow { window: Some(closed) });
    expect(control, asking(ask), proto::Outcome::Done);
    let forget = Verb::WindowForget(WindowTarget { window: "window-2".into() });
    let refused = workspace_verb(&mut daemon.api(), "forget", forget);
    assert_eq!(refused.outcome(), api::Outcome::Refused, "{:?}", refused.answer);
    assert!(get(control).windows.iter().any(|window| window.window_id == "window-2"));
    refused.answer.reason
}

#[test]
#[expect(clippy::too_many_lines, reason = "checks one workspace through several verbs and replays")]
fn the_workstation_applies_tab_and_pane_verbs_with_no_app() {
    use api::workspace_request::{self as request, change::Request as Verb};

    let daemon = workstation();
    let mut control = daemon.connect();
    let mut client = daemon.api();
    make(&mut control, create("pane-of-one", in_new_tab("one")));
    make(&mut control, create("pane-of-two", in_new_tab("two")));
    make(&mut control, create("other-in-two", beside("pane-of-two", proto::Side::Right)));
    make(&mut control, create("third-in-two", beside("other-in-two", proto::Side::Right)));
    put(&mut control, "window-1", &["one", "two"]);
    let before_focus = get(&mut control);
    let guarded = client.ask(api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(request::Request::Change(request::Change {
            request: Some(Verb::PaneFocus(request::PaneFocus { pane: "other-in-two".into() })),
            guards: Some(api::Guards {
                expect: Some(api::Expect {
                    session: Some("not-this-session".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        })),
    }));
    assert_eq!(guarded.outcome(), api::Outcome::Refused, "{:?}", guarded.answer);
    assert!(guarded.answer.reason.contains("guard session"));
    assert_eq!(get(&mut control), before_focus);
    let focus = workspace_verb(
        &mut client,
        "focus-two",
        Verb::PaneFocus(request::PaneFocus { pane: "other-in-two".into() }),
    );
    assert_eq!(focus.outcome(), api::Outcome::Done, "{:?}", focus.answer);
    assert_eq!(get(&mut control).windows[0].active_tab.as_deref(), Some("two"));
    assert_eq!(eval(&mut control, "return zeno.pane.focused().pane"), "other-in-two");

    let reorder = |after: &str| {
        Verb::TabReorder(request::TabReorder {
            tab: "two".into(),
            after: Some(after.to_string()),
            ..Default::default()
        })
    };
    let before = get(&mut control);
    let unchanged = workspace_verb(&mut client, "after-one", reorder("one"));
    assert_eq!(unchanged.outcome(), api::Outcome::AlreadySo, "{:?}", unchanged.answer);
    let refused = workspace_verb(&mut client, "after-absent", reorder("missing"));
    assert_eq!(refused.outcome(), api::Outcome::Refused);
    assert!(refused.answer.reason.contains("missing"));
    assert_eq!(get(&mut control), before);
    let moved = workspace_verb(
        &mut client,
        "to-first",
        Verb::TabReorder(request::TabReorder {
            tab: "two".into(),
            index: Some(1),
            ..Default::default()
        }),
    );
    assert_eq!(moved.outcome(), api::Outcome::Done, "{:?}", moved.answer);
    assert_eq!(tabs_of(&get(&mut control), "window-1"), ["two", "one"]);

    let zoom = |panes: &[&str]| {
        Verb::TabZoom(request::TabZoom {
            tab: "two".into(),
            panes: panes.iter().map(ToString::to_string).collect(),
        })
    };
    let foreign = workspace_verb(&mut client, "foreign-zoom", zoom(&["pane-of-one"]));
    assert_eq!(foreign.outcome(), api::Outcome::Refused);
    assert!(foreign.answer.reason.contains("pane-of-one") && foreign.answer.reason.contains("two"));
    let zoomed = workspace_verb(&mut client, "zoom-two", zoom(&["other-in-two", "pane-of-two"]));
    assert_eq!(zoomed.outcome(), api::Outcome::Done, "{:?}", zoomed.answer);
    assert_eq!(
        eval(&mut control, "return zeno.tab.active().zoomed"),
        serde_json::json!(["other-in-two", "pane-of-two"])
    );
    let one_tile = workspace_verb(&mut client, "zoom-one", zoom(&["pane-of-two"]));
    assert_eq!(one_tile.outcome(), api::Outcome::Done, "{:?}", one_tile.answer);
    let unzoomed = workspace_verb(
        &mut client,
        "unzoom",
        Verb::TabUnzoom(request::TabTarget { tab: "two".into() }),
    );
    assert_eq!(unzoomed.outcome(), api::Outcome::Done, "{:?}", unzoomed.answer);
    assert_eq!(eval(&mut control, "return zeno.tab.active().zoomed"), serde_json::json!([]));

    let new = Verb::TabNew(request::TabNew {
        window: Some("window-1".into()),
        name: Some("new workspace pane".into()),
        focus: true,
        ..Default::default()
    });
    let made = workspace_verb(&mut client, "make-one", new.clone());
    assert_eq!(made.outcome(), api::Outcome::Done, "{:?}", made.answer);
    let again = workspace_verb(&mut client, "make-one", new);
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(made.answer.detail, again.answer.detail);
    let Some(api::answer::Detail::MadeTab(made)) = made.answer.detail else {
        panic!("missing new tab")
    };
    let before = get(&mut control);
    let refusing = workspace_verb(
        &mut client,
        "close-missing",
        Verb::TabClose(request::TabTarget { tab: "missing".into() }),
    );
    assert_eq!(refusing.outcome(), api::Outcome::Refused);
    assert_eq!(get(&mut control), before);
    let close = Verb::TabClose(request::TabTarget { tab: made.tab.clone() });
    assert_eq!(
        workspace_verb(&mut client, "close-made", close.clone()).outcome(),
        api::Outcome::Done
    );
    assert_eq!(workspace_verb(&mut client, "close-made", close).outcome(), api::Outcome::AlreadySo);
    let closed = snapshot(&mut control).closed;
    assert!(closed.iter().any(|record| record.pane == made.pane && record.tab == made.tab));
}

#[test]
fn a_forwarded_workspace_move_keeps_the_pane_on_its_daemon() {
    use api::workspace_request::{self as request, change::Request as Verb};

    let local = workstation();
    let remote = daemon();
    let (mut control, mut far) = (local.connect(), remote.connect());
    make(&mut control, create("pane-of-local-tab", in_new_tab("local-tab")));
    make(&mut far, create("pane-of-remote-tab", in_new_tab("remote-tab")));
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let (mut near_log, mut far_log) = (following(&local), following(&remote));
    let link = crate::linked::link(&local, &remote, &mut near_log, 1);
    // The remote daemon can introduce itself before it registers the workstation link.
    crate::linked::wait_for_links(&mut far_log, 1);
    events.event_matching("remote pane for workspace moves", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "pane-of-remote-tab"))
    });
    let mut window = window("window-1", &["local-tab", "remote-tab"]);
    window.tabs[1].regions[0].daemon = "far".into();
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(window) })),
        proto::Outcome::Done,
    );
    let mut client = remote.api();
    let moved = workspace_verb(
        &mut client,
        "move-across",
        Verb::PaneMove(request::PaneMove {
            pane: "pane-of-remote-tab".into(),
            tab: Some("local-tab".into()),
            window: None,
            split: None,
            ..Default::default()
        }),
    );
    assert_eq!(moved.outcome(), api::Outcome::Done, "{:?}", moved.answer);
    let held = snapshot(&mut far);
    assert_eq!(held.panes[0].pane, "pane-of-remote-tab");
    assert_eq!(held.tabs[0].tab, "local-tab");
    let near = snapshot(&mut control);
    assert_eq!(near.panes[0].pane, "pane-of-local-tab");
    assert_eq!(near.tabs[0].layout_generation, held.tabs[0].layout_generation);

    let name = workspace_verb(
        &mut client,
        "rename-span",
        Verb::TabRename(request::TabRename {
            tab: "local-tab".into(),
            name: Some("Shared tab".into()),
        }),
    );
    assert_eq!(name.outcome(), api::Outcome::Done, "{:?}", name.answer);
    for snapshot in [snapshot(&mut control), snapshot(&mut far)] {
        assert_eq!(
            snapshot.tabs[0].label.as_ref().and_then(|label| label.text.as_deref()),
            Some("Shared tab")
        );
    }

    crate::linked::cut(link, &mut near_log, &mut far_log, 1);
    let close = Verb::TabClose(request::TabTarget { tab: "local-tab".into() });
    let workspace = get(&mut control);
    let refused = workspace_verb(&mut local.api(), "close-without-link", close.clone());
    assert_eq!(refused.outcome(), api::Outcome::Refused, "{:?}", refused.answer);
    assert!(refused.answer.reason.contains("far"));
    assert_eq!(get(&mut control), workspace);
    for snapshot in [snapshot(&mut control), snapshot(&mut far)] {
        assert_eq!(snapshot.panes.len(), 1);
        assert!(snapshot.closed.is_empty());
    }
    let _link = crate::linked::link(&local, &remote, &mut near_log, 2);
    crate::linked::wait_for_links(&mut far_log, 2);
    let close = workspace_verb(&mut client, "close-span", close);
    assert_eq!(close.outcome(), api::Outcome::Done, "{:?}", close.answer);
    for snapshot in [snapshot(&mut control), snapshot(&mut far)] {
        assert!(snapshot.panes.is_empty());
        assert_eq!(snapshot.closed.len(), 1);
        assert_eq!(snapshot.closed[0].tab, "local-tab");
    }
}

#[test]
fn a_hidden_tab_closes_with_the_same_reopen_record() {
    use api::workspace_request::{TabTarget, change::Request as Verb};

    let daemon = workstation();
    let mut control = daemon.connect();
    make(&mut control, create("hidden-pane", in_new_hidden_tab("hidden-tab")));
    let before = get(&mut control);
    let closed = workspace_verb(
        &mut daemon.api(),
        "close-hidden",
        Verb::TabClose(TabTarget { tab: "hidden-tab".into() }),
    );
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);
    assert_eq!(get(&mut control), before);
    let held = snapshot(&mut control);
    assert!(held.panes.is_empty());
    assert_eq!(held.closed[0].pane, "hidden-pane");
    assert_eq!(held.closed[0].tab, "hidden-tab");
}

#[test]
fn window_verbs_adopt_keep_and_reopen_tabs_without_a_shell() {
    use api::workspace_request::{self as request, change::Request as Verb};

    let daemon = workstation();
    let mut control = daemon.connect();
    let mut client = daemon.api();
    make(&mut control, create("pane-of-main", in_new_tab("main")));
    make(&mut control, create("pane-of-spare", in_new_tab("spare")));
    let before = put(&mut control, "window-1", &["main", "spare"]);
    let target = |window: &str| request::WindowTarget { window: window.into() };

    let refused = workspace_verb(&mut client, "last", Verb::WindowClose(target("window-1")));
    assert_eq!(refused.outcome(), api::Outcome::Refused);
    assert!(refused.answer.reason.contains("only window"));
    assert_eq!(get(&mut control), before);

    let new = Verb::WindowNew(request::WindowNew { tab: Some("spare".into()), machine: None });
    let made = workspace_verb(&mut client, "adopt", new.clone());
    assert_eq!(made.outcome(), api::Outcome::Done, "{:?}", made.answer);
    let adopted = get(&mut control);
    let replay = workspace_verb(&mut client, "adopt", new);
    assert_eq!(replay.outcome(), api::Outcome::AlreadySo);
    assert_eq!(made.answer.detail, replay.answer.detail);
    assert_eq!(adopted.workspace_rev, before.workspace_rev + 1);
    assert_eq!(get(&mut control), adopted);
    let Some(api::answer::Detail::MadeWindow(made)) = made.answer.detail else {
        panic!("missing created window")
    };
    assert_eq!(made.window, "window-2");
    assert_eq!(tabs_of(&adopted, "window-1"), ["main"]);
    assert_eq!(tabs_of(&adopted, &made.window), ["spare"]);
    assert_eq!(adopted.focused_window.as_deref(), Some(made.window.as_str()));

    let closed = workspace_verb(&mut client, "close", Verb::WindowClose(target(&made.window)));
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);
    let after = get(&mut control);
    assert!(after.focused_window.is_none());
    assert!(!after.windows[1].open);
    assert_eq!(tabs_of(&after, &made.window), ["spare"]);
    assert_eq!(snapshot(&mut control).panes.len(), 2);

    let focused = workspace_verb(&mut client, "focus", Verb::WindowFocus(target(&made.window)));
    assert_eq!(focused.outcome(), api::Outcome::Done, "{:?}", focused.answer);
    let reopened = get(&mut control);
    assert!(reopened.windows[1].open);
    assert_eq!(reopened.focused_window, Some(made.window));
}

#[test]
fn window_forget_can_recover_after_a_tab_part_already_closed() {
    use api::workspace_request::{WindowTarget, change::Request as Verb};
    use proto::tab_request::{Close, Request};

    let daemon = workstation();
    let mut control = daemon.connect();
    for tab in ["main", "spare", "already-closed"] {
        make(&mut control, create(&format!("pane-of-{tab}"), in_new_tab(tab)));
    }
    put(&mut control, "window-1", &["main"]);
    let mut closed = window("window-2", &["spare", "already-closed"]);
    closed.open = false;
    let ask = Ask::PutWindow(workspace_request::PutWindow { window: Some(closed) });
    expect(&mut control, asking(ask), proto::Outcome::Done);
    let old_part =
        zeno_harness::requests::tab(Request::Close(Close { tab: "already-closed".into() }));
    expect(&mut control, old_part, proto::Outcome::Done);
    assert_eq!(tabs_of(&get(&mut control), "window-2"), ["spare", "already-closed"]);
    until_text(&mut control, "pane-of-spare", "$");

    let forget = Verb::WindowForget(WindowTarget { window: "window-2".into() });
    let answer = workspace_verb(&mut daemon.api(), "forget", forget);
    assert_eq!(answer.outcome(), api::Outcome::Done, "{:?}", answer.answer);
    assert_eq!(get(&mut control).windows.len(), 1);
    assert_eq!(snapshot(&mut control).panes[0].pane, "pane-of-main");
}

#[test]
fn a_linked_window_request_changes_only_its_workstation() {
    use api::workspace_request::{self as request, change::Request as Verb};

    let local = workstation();
    let remote = daemon();
    let mut home = local.connect();
    let mut remote_control = remote.connect();
    put(&mut home, "window-1", &[]);
    let mut near_log = following(&local);
    let _link = link_to_workstation(&local, &remote, &mut near_log);
    let mut client = remote.api();
    let created = workspace_verb(
        &mut client,
        "remote-window",
        Verb::WindowNew(request::WindowNew { tab: None, machine: Some("far".into()) }),
    );
    assert_eq!(created.outcome(), api::Outcome::Done, "{:?}", created.answer);
    let now = get(&mut home);
    assert_eq!(now.focused_window.as_deref(), Some("window-2"));
    assert_eq!(now.windows[1].tabs[0].regions[0].daemon, "far");
    assert_eq!(snapshot(&mut remote_control).panes.len(), 1);
    assert!(snapshot(&mut home).panes.is_empty());
    assert!(snapshot(&mut remote_control).workspace.is_none());
}

#[test]
fn window_frame_validates_before_changing_presentation() {
    use api::workspace_request::{self as request, change::Request as Verb};

    let daemon = workstation();
    let mut control = daemon.connect();
    let mut initial = window("window-1", &[]);
    initial.presentation.as_mut().unwrap().full_screen = true;
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(initial) })),
        proto::Outcome::Done,
    );
    let old = get(&mut control);
    let mut client = daemon.api();
    let frame = |width_points| {
        Verb::WindowSetFrame(request::WindowSetFrame {
            window: "window-1".into(),
            x_points: -30.0,
            y_points: 12.0,
            width_points,
            height_points: 500.0,
            display: Some("side-screen".into()),
        })
    };
    let invalid = workspace_verb(&mut client, "invalid-frame", frame(-1.0));
    assert_eq!(invalid.outcome(), api::Outcome::Refused);
    assert_eq!(get(&mut control), old);
    let valid = workspace_verb(&mut client, "valid-frame", frame(800.0));
    let now = get(&mut control);
    if cfg!(target_os = "macos") {
        assert_eq!(valid.outcome(), api::Outcome::Done, "{:?}", valid.answer);
        let record = &now.windows[0];
        let chrome = record.presentation.as_ref().unwrap();
        assert!(chrome.full_screen && chrome.sidebar);
        assert_eq!(record.display_id.as_deref(), Some("side-screen"));
        assert_eq!(chrome.frame.unwrap().x_points.to_bits(), (-30.0_f64).to_bits());
    } else {
        assert_eq!(valid.answer.refusal(), api::Refusal::Unsupported);
        assert_eq!(now, old);
    }
}

#[test]
fn window_verbs_refuse_an_older_workstation_link() {
    use api::workspace_request::{self as request, change::Request as Verb};

    let local = workstation();
    let remote = daemon_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.22")]);
    let mut control = local.connect();
    let before = put(&mut control, "window-1", &[]);
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    let refused = workspace_verb(
        &mut remote.api(),
        "old-link",
        Verb::WindowFocus(request::WindowTarget { window: "window-1".into() }),
    );
    assert_eq!(refused.outcome(), api::Outcome::Refused);
    assert!(refused.answer.reason.contains("peer_too_old"), "{:?}", refused.answer);
    assert_eq!(get(&mut control), before);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "walks float moves, set_rect, focus, and tiling across two daemons"
)]
fn pane_move_floats_minimizes_switches_windows_demotes_and_tiles_across_daemons() {
    use api::workspace_request::{self as request, change::Request as Verb};
    use api::workspace_snapshot::Bounds;

    let local = workstation();
    let remote = daemon();
    let (mut control, mut far) = (local.connect(), remote.connect());
    make(&mut control, create("local-a", in_new_tab("t1")));
    make(&mut control, create("local-b", beside("local-a", proto::Side::Right)));
    make(&mut control, create("win2-a", in_new_tab("t-win2")));
    make(&mut far, create("far-a", in_new_tab("t2")));
    make(&mut far, create("far-b", beside("far-a", proto::Side::Right)));

    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&local);
    let _link = link_to_workstation(&local, &remote, &mut near_log);
    events.event_matching("far panes linked", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "far-b"))
    });

    let mut w1 = window("window-1", &["t1", "t2"]);
    w1.tabs[0].regions[0].pane = Some("local-a".into());
    w1.tabs[1].regions[0].daemon = "far".into();
    w1.tabs[1].regions[0].pane = Some("far-a".into());
    let mut w2 = window("window-2", &["t-win2"]);
    w2.tabs[0].regions[0].pane = Some("win2-a".into());
    for win in [w1, w2] {
        expect(
            &mut control,
            asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(win) })),
            proto::Outcome::Done,
        );
    }
    expect(
        &mut control,
        asking(Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-1".into() })),
        proto::Outcome::Done,
    );

    let mut client = local.api();
    let mut far_client = remote.api();

    // 1. Float local-b over window-1 with rect and minimized = true.
    let wf_rect =
        Bounds { x_fraction: 0.125, y_fraction: 0.125, width_fraction: 0.5, height_fraction: 0.5 };
    let floated = workspace_verb(
        &mut client,
        "float-local-win",
        Verb::PaneMove(request::PaneMove {
            pane: "local-b".into(),
            floating: Some(true),
            scope: Some("window".into()),
            rect: Some(wf_rect),
            minimized: Some(true),
            ..Default::default()
        }),
    );
    assert_eq!(floated.outcome(), api::Outcome::Done, "{:?}", floated.answer);
    let snap = get(&mut control);
    let win1 = snap.windows.iter().find(|w| w.window_id == "window-1").unwrap();
    assert_eq!(win1.floating.len(), 1);
    assert_eq!(win1.floating[0].pane_id, "local-b");
    assert!(win1.floating[0].minimized);
    assert_eq!(win1.floating[0].bounds.unwrap().x_fraction.to_bits(), 0.125_f32.to_bits());
    assert!(win1.focused_float.is_none());

    // 2. pane.focus on minimized window float unminimizes, raises, sets focused_float, and updates
    //    zeno.pane.focused().
    let focused = workspace_verb(
        &mut client,
        "focus-local-win-float",
        Verb::PaneFocus(request::PaneFocus { pane: "local-b".into() }),
    );
    assert_eq!(focused.outcome(), api::Outcome::Done, "{:?}", focused.answer);
    let snap = get(&mut control);
    let win1 = snap.windows.iter().find(|w| w.window_id == "window-1").unwrap();
    assert!(!win1.floating[0].minimized);
    assert_eq!(win1.focused_float.as_deref(), Some("local-b"));
    assert_eq!(eval(&mut control, "return zeno.pane.focused().pane"), "local-b");

    // 3. pane.set_rect updates window float bounds; refuses on a tiled pane.
    let resized = workspace_verb(
        &mut client,
        "resize-local-win-float",
        Verb::PaneSetRect(request::PaneSetRect {
            pane: "local-b".into(),
            rect: Some(Bounds {
                x_fraction: 0.25,
                y_fraction: 0.25,
                width_fraction: 0.5,
                height_fraction: 0.5,
            }),
        }),
    );
    assert_eq!(resized.outcome(), api::Outcome::Done, "{:?}", resized.answer);
    let snap = get(&mut control);
    let win1 = snap.windows.iter().find(|w| w.window_id == "window-1").unwrap();
    assert_eq!(win1.floating[0].bounds.unwrap().x_fraction.to_bits(), 0.25_f32.to_bits());

    let tiled_rect = workspace_verb(
        &mut client,
        "resize-tiled",
        Verb::PaneSetRect(request::PaneSetRect { pane: "local-a".into(), rect: Some(wf_rect) }),
    );
    assert_eq!(tiled_rect.outcome(), api::Outcome::Refused, "{:?}", tiled_rect.answer);
    assert!(tiled_rect.answer.reason.contains("not floating"), "{:?}", tiled_rect.answer);

    // 4. Minimize & restore window float via pane.move without re-specifying floating/scope.
    let min = workspace_verb(
        &mut client,
        "min-local-win",
        Verb::PaneMove(request::PaneMove {
            pane: "local-b".into(),
            minimized: Some(true),
            ..Default::default()
        }),
    );
    assert_eq!(min.outcome(), api::Outcome::Done, "{:?}", min.answer);
    assert!(get(&mut control).windows[0].floating[0].minimized);
    assert!(get(&mut control).windows[0].focused_float.is_none());

    let restore = workspace_verb(
        &mut client,
        "restore-local-win",
        Verb::PaneMove(request::PaneMove {
            pane: "local-b".into(),
            minimized: Some(false),
            ..Default::default()
        }),
    );
    assert_eq!(restore.outcome(), api::Outcome::Done, "{:?}", restore.answer);
    assert!(!get(&mut control).windows[0].floating[0].minimized);

    // 5. Float remote pane far-b over window-1 via remote client (forwarded to workstation), then
    //    move it to window-2, then demote to tab float on t2, then tile back.
    let far_float = workspace_verb(
        &mut far_client,
        "float-far-win",
        Verb::PaneMove(request::PaneMove {
            pane: "far-b".into(),
            floating: Some(true),
            scope: Some("window".into()),
            rect: Some(wf_rect),
            ..Default::default()
        }),
    );
    assert_eq!(far_float.outcome(), api::Outcome::Done, "{:?}", far_float.answer);
    let snap = get(&mut control);
    let win1 = snap.windows.iter().find(|w| w.window_id == "window-1").unwrap();
    assert!(win1.floating.iter().any(|f| f.pane_id == "far-b" && f.daemon == "far"));
    let far_snap = snapshot(&mut far);
    let far_b = far_snap.panes.iter().find(|p| p.pane == "far-b").unwrap();
    assert_eq!(far_b.window_float.as_ref().map(|wf| wf.window_id.as_str()), Some("window-1"));

    // Move far-b from window-1 to window-2.
    let to_win2 = workspace_verb(
        &mut client,
        "move-far-win2",
        Verb::PaneMove(request::PaneMove {
            pane: "far-b".into(),
            floating: Some(true),
            scope: Some("window".into()),
            window: Some("window-2".into()),
            ..Default::default()
        }),
    );
    assert_eq!(to_win2.outcome(), api::Outcome::Done, "{:?}", to_win2.answer);
    let snap = get(&mut control);
    assert!(!snap.windows[0].floating.iter().any(|f| f.pane_id == "far-b"));
    assert!(snap.windows[1].floating.iter().any(|f| f.pane_id == "far-b"));
    let far_snap = snapshot(&mut far);
    let far_b = far_snap.panes.iter().find(|p| p.pane == "far-b").unwrap();
    assert_eq!(far_b.window_float.as_ref().map(|wf| wf.window_id.as_str()), Some("window-2"));

    // Demote far-b from window float to minimized tab float over t2.
    let demoted = workspace_verb(
        &mut client,
        "demote-far-tab",
        Verb::PaneMove(request::PaneMove {
            pane: "far-b".into(),
            floating: Some(true),
            scope: Some("tab".into()),
            tab: Some("t2".into()),
            rect: Some(wf_rect),
            minimized: Some(true),
            ..Default::default()
        }),
    );
    assert_eq!(demoted.outcome(), api::Outcome::Done, "{:?}", demoted.answer);
    let snap = get(&mut control);
    assert!(snap.windows[1].floating.is_empty());
    let far_snap = snapshot(&mut far);
    let t2 = far_snap.tabs.iter().find(|t| t.tab == "t2").unwrap();
    let t2_floats = &t2.floating.as_ref().unwrap().panes;
    assert_eq!(t2_floats.len(), 1);
    assert!(t2_floats[0].minimized);

    // pane.set_rect on tab float updates its bounds.
    let resized_tab = workspace_verb(
        &mut client,
        "resize-far-tab",
        Verb::PaneSetRect(request::PaneSetRect {
            pane: "far-b".into(),
            rect: Some(Bounds {
                x_fraction: 0.25,
                y_fraction: 0.125,
                width_fraction: 0.5,
                height_fraction: 0.75,
            }),
        }),
    );
    assert_eq!(resized_tab.outcome(), api::Outcome::Done, "{:?}", resized_tab.answer);
    let far_snap = snapshot(&mut far);
    let t2 = far_snap.tabs.iter().find(|t| t.tab == "t2").unwrap();
    assert_eq!(
        t2.floating.as_ref().unwrap().panes[0].bounds.unwrap().x_fraction.to_bits(),
        0.25_f32.to_bits()
    );

    // pane.focus on minimized tab float unminimizes, switches active tab to t2, and clears
    // focused_float on window-1.
    let focused_tab = workspace_verb(
        &mut client,
        "focus-far-tab-float",
        Verb::PaneFocus(request::PaneFocus { pane: "far-b".into() }),
    );
    assert_eq!(focused_tab.outcome(), api::Outcome::Done, "{:?}", focused_tab.answer);
    let far_snap = snapshot(&mut far);
    let t2 = far_snap.tabs.iter().find(|t| t.tab == "t2").unwrap();
    assert!(!t2.floating.as_ref().unwrap().panes[0].minimized);
    let snap = get(&mut control);
    assert_eq!(snap.windows[0].active_tab.as_deref(), Some("t2"));
    assert!(snap.windows[0].focused_float.is_none());

    // Tile both floats back: local-b (window float, no explicit tab -> lands in active tab) and
    // far-b (tab float -> returns to split tree in t2).
    let tiled_far = workspace_verb(
        &mut client,
        "tile-far",
        Verb::PaneMove(request::PaneMove {
            pane: "far-b".into(),
            floating: Some(false),
            ..Default::default()
        }),
    );
    assert_eq!(tiled_far.outcome(), api::Outcome::Done, "{:?}", tiled_far.answer);
    let far_snap = snapshot(&mut far);
    let t2 = far_snap.tabs.iter().find(|t| t.tab == "t2").unwrap();
    assert!(t2.floating.as_ref().is_none_or(|f| f.panes.is_empty()));

    let tiled_local = workspace_verb(
        &mut client,
        "tile-local",
        Verb::PaneMove(request::PaneMove {
            pane: "local-b".into(),
            floating: Some(false),
            tab: Some("t1".into()),
            ..Default::default()
        }),
    );
    assert_eq!(tiled_local.outcome(), api::Outcome::Done, "{:?}", tiled_local.answer);
    let snap = get(&mut control);
    assert!(snap.windows[0].floating.is_empty());
    let local_snap = snapshot(&mut control);
    let local_b = local_snap.panes.iter().find(|p| p.pane == "local-b").unwrap();
    assert!(local_b.window_float.is_none());
    assert_eq!(tiled_tab_of(&local_snap, "local-b"), Some("t1"));
}

fn node_contains_pane(node: &proto::Node, pane: &str) -> bool {
    match &node.node {
        Some(proto::node::Node::Pane(id)) => id == pane,
        Some(proto::node::Node::Split(split)) => {
            split.first.as_deref().is_some_and(|n| node_contains_pane(n, pane))
                || split.second.as_deref().is_some_and(|n| node_contains_pane(n, pane))
        }
        _ => false,
    }
}

fn tiled_tab_of<'a>(snap: &'a proto::Snapshot, pane: &str) -> Option<&'a str> {
    snap.tabs.iter().find_map(|tab| {
        tab.root
            .as_ref()
            .is_some_and(|root| node_contains_pane(root, pane))
            .then_some(tab.tab.as_str())
    })
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "tests API and Lua placed pane.new across local and remote daemons"
)]
fn placed_pane_new_creates_window_and_tab_floats_and_tiled_panes_locally_and_remotely() {
    use api::workspace_snapshot::Bounds;

    let local = workstation();
    let remote = daemon();
    let (mut control, mut far) = (local.connect(), remote.connect());
    make(&mut control, create("local-a", in_new_tab("t1")));
    make(&mut far, create("far-a", in_new_tab("t2")));

    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&local);
    let _link = link_to_workstation(&local, &remote, &mut near_log);
    events.event_matching("far pane linked", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "far-a"))
    });

    let mut w1 = window("window-1", &["t1", "t2"]);
    w1.tabs[0].regions[0].pane = Some("local-a".into());
    w1.tabs[1].regions[0].daemon = "far".into();
    w1.tabs[1].regions[0].pane = Some("far-a".into());
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(w1) })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        asking(Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-1".into() })),
        proto::Outcome::Done,
    );

    let mut client = local.api();
    let mut far_client = remote.api();

    // 1. Public API NewPane creating a local window float + idempotent replay.
    let rect = Bounds {
        x_fraction: 0.125,
        y_fraction: 0.125,
        width_fraction: 0.75,
        height_fraction: 0.625,
    };
    let req = api::NewPane {
        operation: "new-local-wf".into(),
        name: "scratch".into(),
        quiet: Some(true),
        floating: Some(true),
        scope: Some("window".into()),
        rect: Some(rect),
        ..Default::default()
    };
    let made = client.ask(new_pane(req.clone()));
    assert_eq!(made.outcome(), api::Outcome::Done, "{:?}", made.answer);
    let Some(api::answer::Detail::Made(made_pane)) = made.answer.detail.clone() else {
        panic!("expected Made detail, got {:?}", made.answer);
    };
    let replay = client.ask(new_pane(req));
    assert_eq!(replay.outcome(), api::Outcome::AlreadySo, "{:?}", replay.answer);
    assert_eq!(replay.answer.detail, made.answer.detail);

    let snap = get(&mut control);
    let wf = snap.windows[0]
        .floating
        .iter()
        .find(|f| f.pane_id == made_pane.pane)
        .expect("new local window float in workspace");
    assert_eq!(wf.daemon, "local");
    assert!(!wf.minimized);
    assert_eq!(wf.bounds.unwrap().width_fraction.to_bits(), 0.75_f32.to_bits());
    let local_snap = snapshot(&mut control);
    let record = local_snap.panes.iter().find(|p| p.pane == made_pane.pane).unwrap();
    assert!(record.quiet);
    assert_eq!(record.name.as_deref(), Some("scratch"));
    assert_eq!(record.window_float.as_ref().map(|wf| wf.window_id.as_str()), Some("window-1"));

    // 2. Public API NewPane called on remote daemon (forwarded to workstation) creates a window
    //    float on `far`.
    let far_made = far_client.ask(new_pane(api::NewPane {
        operation: "new-far-wf".into(),
        floating: Some(true),
        scope: Some("window".into()),
        rect: Some(rect),
        minimized: Some(true),
        ..Default::default()
    }));
    assert_eq!(far_made.outcome(), api::Outcome::Done, "{:?}", far_made.answer);
    let Some(api::answer::Detail::Made(far_pane)) = far_made.answer.detail else {
        panic!("expected Made detail, got {:?}", far_made.answer);
    };
    let snap = get(&mut control);
    let far_wf = snap.windows[0]
        .floating
        .iter()
        .find(|f| f.pane_id == far_pane.pane)
        .expect("remote window float in workspace");
    assert_eq!(far_wf.daemon, "far");
    assert!(far_wf.minimized);
    assert!(snapshot(&mut far).panes.iter().any(|p| p.pane == far_pane.pane));

    // 3. Public API NewPane creating a minimized tab float in t1.
    let tf_made = client.ask(new_pane(api::NewPane {
        operation: "new-tab-float".into(),
        tab: Some("t1".into()),
        floating: Some(true),
        scope: Some("tab".into()),
        rect: Some(rect),
        minimized: Some(true),
        ..Default::default()
    }));
    assert_eq!(tf_made.outcome(), api::Outcome::Done, "{:?}", tf_made.answer);
    let Some(api::answer::Detail::Made(tf_pane)) = tf_made.answer.detail else {
        panic!("expected Made detail, got {:?}", tf_made.answer);
    };
    let local_snap = snapshot(&mut control);
    let t1 = local_snap.tabs.iter().find(|t| t.tab == "t1").unwrap();
    let tf_entry = t1
        .floating
        .as_ref()
        .unwrap()
        .panes
        .iter()
        .find(|e| matches!(&e.member, Some(proto::floating_pane::Member::Pane(id)) if id == &tf_pane.pane))
        .expect("new tab float in t1");
    assert!(tf_entry.minimized);

    // 4. Public API NewPane creating a tiled pane inside t1 with split = "right".
    let tiled_made = client.ask(new_pane(api::NewPane {
        operation: "new-tiled".into(),
        tab: Some("t1".into()),
        split: Some("right".into()),
        ..Default::default()
    }));
    assert_eq!(tiled_made.outcome(), api::Outcome::Done, "{:?}", tiled_made.answer);
    let Some(api::answer::Detail::Made(tiled_pane)) = tiled_made.answer.detail else {
        panic!("expected Made detail, got {:?}", tiled_made.answer);
    };
    let local_snap = snapshot(&mut control);
    let tiled_record = local_snap.panes.iter().find(|p| p.pane == tiled_pane.pane).unwrap();
    assert!(tiled_record.window_float.is_none());
    assert_eq!(tiled_tab_of(&local_snap, &tiled_pane.pane), Some("t1"));

    // 5. Lua zeno.pane.new with floating = true, scope = "window", await = true from remote.
    let lua_made = eval(
        &mut far,
        r"
local r = zeno.pane.new{
  operation = 'lua-remote-wf',
  floating = true,
  scope = 'window',
  rect = { x = 0.25, y = 0.25, w = 0.5, h = 0.5 },
  quiet = true,
  await = true,
}
return { outcome = r.outcome, pane = r.pane }
",
    );
    assert_eq!(lua_made["outcome"], "done", "{lua_made}");
    let lua_pane_id = lua_made["pane"].as_str().unwrap();
    let snap = get(&mut control);
    assert!(
        snap.windows[0].floating.iter().any(|f| f.pane_id == lua_pane_id && f.daemon == "far"),
        "expected lua-created remote window float {lua_pane_id} in {:?}",
        snap.windows[0].floating
    );

    // 6. If a remote window float leaves its float directly on its own daemon while no app runs,
    //    the workstation's entry goes stale (lower rev). Re-floating over the same window must
    //    replace that stale entry with a higher rev instead of failing on the remote daemon.
    let stale_rev = snap.windows[0]
        .floating
        .iter()
        .find(|f| f.pane_id == far_pane.pane)
        .expect("remote float entry before release")
        .rev;
    expect(
        &mut far,
        session(proto::session_request::Request::WindowFloat(proto::WindowFloatRequest {
            ask: Some(proto::window_float_request::Ask::Release(
                proto::window_float_request::Release {
                    pane: far_pane.pane.clone(),
                    rev: stale_rev,
                    then: proto::window_float_request::Then::Hide as i32,
                },
            )),
        })),
        proto::Outcome::Done,
    );
    let refloated = workspace_verb(
        &mut client,
        "refloat-after-stale-remote-release",
        api::workspace_request::change::Request::PaneMove(api::workspace_request::PaneMove {
            pane: far_pane.pane.clone(),
            floating: Some(true),
            scope: Some("window".into()),
            window: Some("window-1".into()),
            rect: Some(rect),
            ..Default::default()
        }),
    );
    assert_eq!(refloated.outcome(), api::Outcome::Done, "{:?}", refloated.answer);
    let snap = get(&mut control);
    let updated = snap.windows[0]
        .floating
        .iter()
        .find(|f| f.pane_id == far_pane.pane)
        .expect("re-floated remote pane in window-1");
    assert!(
        updated.rev > stale_rev + 1,
        "expected rev above remote release rev {}, got {}",
        stale_rev + 1,
        updated.rev
    );
}

fn tab_floating<'a>(snap: &'a proto::Snapshot, pane: &str) -> Option<&'a str> {
    use proto::floating_pane::Member;
    let holds = |tab: &&proto::Tab| {
        tab.floating.as_ref().is_some_and(|floating| {
            let mut members = floating.panes.iter().filter_map(|entry| entry.member.as_ref());
            members.any(|member| matches!(member, Member::Pane(id) if id == pane))
        })
    };
    snap.tabs.iter().find(holds).map(|tab| tab.tab.as_str())
}

/// A pane's id stands for wherever that pane is, whichever machine runs it, so a pane nobody has
/// selected, in a tab nobody is looking at, still gets its new pane beside it.
#[test]
fn a_new_pane_placed_by_a_panes_id_goes_where_that_pane_is() {
    use api::workspace_request::{self as request, change::Request as Verb};

    let local = workstation();
    let remote = daemon();
    let (mut control, mut far) = (local.connect(), remote.connect());
    make(&mut control, create("shown", in_new_tab("t1")));
    make(&mut control, create("near-a", in_new_tab("t2")));
    make(&mut control, create("near-b", beside("near-a", proto::Side::Right)));
    make(&mut control, create("over", in_new_tab("t5")));
    make(&mut control, create("away", in_new_hidden_tab("t4")));
    make(&mut far, create("far-a", in_new_tab("t3")));
    make(&mut far, create("far-b", beside("far-a", proto::Side::Right)));

    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&local);
    let _link = link_to_workstation(&local, &remote, &mut near_log);
    events.event_matching("far panes linked", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "far-b"))
    });

    let mut back = window("window-2", &["t2", "t3"]);
    back.tabs[0].regions[0].pane = Some("near-a".into());
    back.tabs[1].regions[0].daemon = "far".into();
    back.tabs[1].regions[0].pane = Some("far-a".into());
    let mut front = window("window-1", &["t1"]);
    front.tabs[0].regions[0].pane = Some("shown".into());
    for record in [back, front] {
        let put = workspace_request::PutWindow { window: Some(record) };
        expect(&mut control, asking(Ask::PutWindow(put)), proto::Outcome::Done);
    }
    let focus = workspace_request::FocusWindow { window_id: "window-1".into() };
    expect(&mut control, asking(Ask::FocusWindow(focus)), proto::Outcome::Done);

    let mut client = local.api();
    let mut far_client = remote.api();
    let beside_pane = |operation: &str, pane: &str, scope: &str| api::NewPane {
        operation: operation.into(),
        tab: Some(pane.into()),
        floating: Some(true),
        scope: Some(scope.into()),
        ..Default::default()
    };
    let made = |answer: &ApiAsked| {
        assert_eq!(answer.outcome(), api::Outcome::Done, "{:?}", answer.answer);
        let Some(api::answer::Detail::Made(made)) = &answer.answer.detail else {
            panic!("expected Made detail, got {:?}", answer.answer);
        };
        made.pane.clone()
    };
    let over = |control: &mut Control, pane: &str| -> Option<String> {
        get(control)
            .windows
            .into_iter()
            .find(|record| record.floating.iter().any(|float| float.pane_id == pane))
            .map(|record| record.window_id)
    };

    let in_tab = made(&client.ask(new_pane(beside_pane("near-tab", "near-b", "tab"))));
    assert_eq!(tab_floating(&snapshot(&mut control), &in_tab), Some("t2"));
    let in_tab = made(&far_client.ask(new_pane(beside_pane("far-tab", "far-b", "tab"))));
    assert_eq!(tab_floating(&snapshot(&mut far), &in_tab), Some("t3"));
    let tiled = api::NewPane {
        operation: "near-tiled".into(),
        tab: Some("near-b".into()),
        split: Some("down".into()),
        ..Default::default()
    };
    let tiled = made(&client.ask(new_pane(tiled)));
    assert_eq!(tiled_tab_of(&snapshot(&mut control), &tiled), Some("t2"));

    for (operation, named) in [("by-pane", "near-b"), ("by-tab", "t2")] {
        let float = made(&client.ask(new_pane(beside_pane(operation, named, "window"))));
        assert_eq!(over(&mut control, &float).as_deref(), Some("window-2"), "{operation}");
    }
    let float = made(&far_client.ask(new_pane(beside_pane("by-far", "far-b", "window"))));
    assert_eq!(over(&mut control, &float).as_deref(), Some("window-2"));
    let beside_float = made(&client.ask(new_pane(beside_pane("by-float", &float, "window"))));
    assert_eq!(over(&mut control, &beside_float).as_deref(), Some("window-2"));

    // A float given no window goes over the pane's own, and one already floating stays there.
    for (operation, pane) in [("move-near", "near-b"), ("move-far", "far-b"), ("again", "far-b")] {
        let moved = request::PaneMove {
            pane: pane.into(),
            floating: Some(true),
            scope: Some("window".into()),
            ..Default::default()
        };
        let moved = workspace_verb(&mut client, operation, Verb::PaneMove(moved));
        assert_ne!(moved.outcome(), api::Outcome::Refused, "{operation}: {:?}", moved.answer);
        assert_eq!(over(&mut control, pane).as_deref(), Some("window-2"), "{operation}");
    }

    let refused = |answer: &ApiAsked, why: &str| {
        assert_eq!(answer.outcome(), api::Outcome::Refused, "{:?}", answer.answer);
        assert!(answer.answer.reason.contains(why), "{:?}", answer.answer);
        answer.answer.refusal()
    };
    let hidden = client.ask(new_pane(beside_pane("by-hidden", "away", "window")));
    refused(&hidden, "pane away is hidden");
    let nothing = client.ask(new_pane(beside_pane("by-nothing", "nobody", "tab")));
    assert_eq!(refused(&nothing, "no tab or pane is called nobody"), api::Refusal::NotFound);
    let elsewhere = api::NewPane {
        window: Some("window-1".into()),
        ..beside_pane("not-there", "t2", "window")
    };
    refused(&client.ask(new_pane(elsewhere)), "window window-1 does not hold tab t2");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies quick terminal, invalid combinations, and bounds sentences"
)]
fn float_verbs_refuse_quick_terminal_invalid_combinations_and_bad_bounds() {
    use api::workspace_request::{self as request, change::Request as Verb};
    use api::workspace_snapshot::Bounds;

    let daemon = workstation();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    put(&mut control, "window-1", &["t1"]);
    let qt = expect(
        &mut control,
        session(S::EnsureQuickTerminal(proto::session_request::EnsureQuickTerminal::default())),
        proto::Outcome::Done,
    );
    let Some(proto::answer::Detail::QuickTerminal(qt_pane)) = qt.answer.detail else {
        panic!("expected quick terminal pane, got {:?}", qt.answer);
    };

    let mut client = daemon.api();
    let valid_rect =
        Bounds { x_fraction: 0.1, y_fraction: 0.1, width_fraction: 0.5, height_fraction: 0.5 };

    // Quick terminal refused on pane.move and pane.set_rect.
    let qt_move = workspace_verb(
        &mut client,
        "qt-move",
        Verb::PaneMove(request::PaneMove {
            pane: qt_pane.pane.clone(),
            floating: Some(true),
            scope: Some("window".into()),
            ..Default::default()
        }),
    );
    assert_eq!(qt_move.outcome(), api::Outcome::Refused, "{:?}", qt_move.answer);
    assert!(qt_move.answer.reason.contains("quick terminal"), "{:?}", qt_move.answer);

    let qt_rect = workspace_verb(
        &mut client,
        "qt-rect",
        Verb::PaneSetRect(request::PaneSetRect {
            pane: qt_pane.pane.clone(),
            rect: Some(valid_rect),
        }),
    );
    assert_eq!(qt_rect.outcome(), api::Outcome::Refused, "{:?}", qt_rect.answer);
    assert!(qt_rect.answer.reason.contains("quick terminal"), "{:?}", qt_rect.answer);

    let beside_qt = client.ask(new_pane(api::NewPane {
        operation: "qt-beside".into(),
        tab: Some(qt_pane.pane.clone()),
        floating: Some(true),
        ..Default::default()
    }));
    assert_eq!(beside_qt.outcome(), api::Outcome::Refused, "{:?}", beside_qt.answer);
    assert!(beside_qt.answer.reason.contains("quick terminal"), "{:?}", beside_qt.answer);

    // Invalid option combinations on pane.move.
    let bad_moves: &[(&str, request::PaneMove)] = &[
        (
            "scope-without-floating",
            request::PaneMove {
                pane: "p1".into(),
                scope: Some("window".into()),
                ..Default::default()
            },
        ),
        (
            "floating-with-split",
            request::PaneMove {
                pane: "p1".into(),
                floating: Some(true),
                split: Some("right".into()),
                ..Default::default()
            },
        ),
        (
            "tile-with-rect",
            request::PaneMove {
                pane: "p1".into(),
                floating: Some(false),
                rect: Some(valid_rect),
                ..Default::default()
            },
        ),
        (
            "window-scope-with-tab",
            request::PaneMove {
                pane: "p1".into(),
                floating: Some(true),
                scope: Some("window".into()),
                tab: Some("t1".into()),
                ..Default::default()
            },
        ),
        (
            "bogus-scope",
            request::PaneMove {
                pane: "p1".into(),
                floating: Some(true),
                scope: Some("bogus".into()),
                ..Default::default()
            },
        ),
    ];
    for (op, mv) in bad_moves {
        let answer = workspace_verb(&mut client, op, Verb::PaneMove(mv.clone()));
        assert_eq!(answer.outcome(), api::Outcome::Refused, "{op}: {:?}", answer.answer);
    }

    // Invalid option combinations on placed pane.new.
    for (op, req) in [
        (
            "new-float-with-split",
            api::NewPane {
                operation: "new-float-with-split".into(),
                floating: Some(true),
                split: Some("left".into()),
                ..Default::default()
            },
        ),
        (
            "new-bogus-scope",
            api::NewPane {
                operation: "new-bogus-scope".into(),
                floating: Some(true),
                scope: Some("bogus".into()),
                ..Default::default()
            },
        ),
    ] {
        let answer = client.ask(new_pane(req));
        assert_eq!(answer.outcome(), api::Outcome::Refused, "{op}: {:?}", answer.answer);
    }

    // Invalid bounds produce the exact workstation Refused sentences.
    let nan_rect = workspace_verb(
        &mut client,
        "nan-rect",
        Verb::PaneSetRect(request::PaneSetRect {
            pane: "p1".into(),
            rect: Some(Bounds {
                x_fraction: f32::NAN,
                y_fraction: 0.1,
                width_fraction: 0.5,
                height_fraction: 0.5,
            }),
        }),
    );
    assert_eq!(nan_rect.outcome(), api::Outcome::Refused, "{:?}", nan_rect.answer);
    assert!(
        nan_rect.answer.reason.contains("the bounds of floating pane p1 are not numbers"),
        "{:?}",
        nan_rect.answer
    );

    let oob_rect = workspace_verb(
        &mut client,
        "oob-rect",
        Verb::PaneSetRect(request::PaneSetRect {
            pane: "p1".into(),
            rect: Some(Bounds {
                x_fraction: 0.8,
                y_fraction: 0.1,
                width_fraction: 0.5,
                height_fraction: 0.5,
            }),
        }),
    );
    assert_eq!(oob_rect.outcome(), api::Outcome::Refused, "{:?}", oob_rect.answer);
    assert!(
        oob_rect
            .answer
            .reason
            .contains("the bounds of floating pane p1 must fit inside the window"),
        "{:?}",
        oob_rect.answer
    );
}

#[test]
fn window_float_move_retries_cleanly_after_a_dropped_link_under_one_operation() {
    use api::workspace_request::{self as request, change::Request as Verb};
    use api::workspace_snapshot::Bounds;

    let local = workstation();
    let remote = daemon();
    let (mut control, mut far) = (local.connect(), remote.connect());
    make(&mut control, create("local-a", in_new_tab("t1")));
    make(&mut far, create("far-a", in_new_tab("t2")));

    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let (mut near_log, mut far_log) = (following(&local), following(&remote));
    let link = crate::linked::link(&local, &remote, &mut near_log, 1);
    events.event_matching("far pane linked", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "far-a"))
    });

    let mut w1 = window("window-1", &["t1", "t2"]);
    w1.tabs[0].regions[0].pane = Some("local-a".into());
    w1.tabs[1].regions[0].daemon = "far".into();
    w1.tabs[1].regions[0].pane = Some("far-a".into());
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(w1) })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        asking(Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-1".into() })),
        proto::Outcome::Done,
    );

    // Stage Step 1 (PutFloat on workstation) without Step 2 (WindowFloat on far), simulating a
    // link drop between Step 1 and Step 2, then cut the link.
    let rect =
        Bounds { x_fraction: 0.25, y_fraction: 0.25, width_fraction: 0.5, height_fraction: 0.5 };
    expect(
        &mut control,
        asking(Ask::PutFloat(workspace_request::PutFloat {
            window_id: "window-1".into(),
            daemon: "far".into(),
            pane_id: "far-a".into(),
            bounds: Some(proto::FloatingBounds {
                x_fraction: rect.x_fraction,
                y_fraction: rect.y_fraction,
                width_fraction: rect.width_fraction,
                height_fraction: rect.height_fraction,
            }),
            minimized: false,
            above_rev: 0,
        })),
        proto::Outcome::Done,
    );
    let rev_before = get(&mut control).windows[0].floating[0].rev;
    crate::linked::cut(link, &mut near_log, &mut far_log, 1);

    let mut client = local.api();
    let mv = Verb::PaneMove(request::PaneMove {
        pane: "far-a".into(),
        floating: Some(true),
        scope: Some("window".into()),
        rect: Some(rect),
        ..Default::default()
    });
    let dropped = workspace_verb(&mut client, "wf-retry", mv.clone());
    assert_ne!(dropped.outcome(), api::Outcome::Done, "{:?}", dropped.answer);
    let after_drop = get(&mut control);
    assert_eq!(after_drop.windows[0].floating.len(), 1);
    assert_eq!(after_drop.windows[0].floating[0].rev, rev_before);

    // Reconnect the link and retry under the exact same operation: finishes cleanly without
    // doubling the entry or bumping rev, and a third call returns AlreadySo.
    let _link = crate::linked::link(&local, &remote, &mut near_log, 2);
    let retried = workspace_verb(&mut client, "wf-retry", mv.clone());
    assert_eq!(retried.outcome(), api::Outcome::Done, "{:?}", retried.answer);
    let after_retry = get(&mut control);
    assert_eq!(after_retry.windows[0].floating.len(), 1);
    assert_eq!(after_retry.windows[0].floating[0].rev, rev_before);
    let far_snap = snapshot(&mut far);
    let far_a = far_snap.panes.iter().find(|p| p.pane == "far-a").unwrap();
    assert_eq!(far_a.window_float.as_ref().map(|wf| wf.rev), Some(rev_before));
    assert_eq!(far_a.window_float.as_ref().map(|wf| wf.window_id.as_str()), Some("window-1"));

    let again = workspace_verb(&mut client, "wf-retry", mv);
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
}

fn scratchpad_lua_from_docs() -> &'static str {
    let doc = include_str!("../../../../docs/cli/plugins.md");
    let section = doc
        .split_once("## Example: a toggleable scratchpad")
        .expect("scratchpad section in docs/cli/plugins.md")
        .1;
    let after_fence =
        section.split_once("```lua\n").expect("lua fenced block in scratchpad section").1;
    let body = after_fence.split_once("\n```").expect("closing lua fence in scratchpad section").0;
    assert!(body.contains("zeno.action(\"scratchpad\""), "unexpected scratchpad body: {body}");
    body
}

#[test]
fn scratchpad_docs_example_toggles_headlessly_across_local_and_remote_daemons() {
    let local = workstation();
    let remote = daemon();
    let (mut control, mut far) = (local.connect(), remote.connect());
    make(&mut control, create("local-a", in_new_tab("t1")));
    make(&mut far, create("far-a", in_new_tab("t2")));

    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&local);
    let _link = crate::linked::link(&local, &remote, &mut near_log, 1);
    events.event_matching("far pane linked", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "far-a"))
    });

    let mut w1 = window("window-1", &["t1", "t2"]);
    w1.tabs[0].regions[0].pane = Some("local-a".into());
    w1.tabs[1].regions[0].daemon = "far".into();
    w1.tabs[1].regions[0].pane = Some("far-a".into());
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(w1) })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        asking(Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-1".into() })),
        proto::Outcome::Done,
    );

    // Load the exact Lua example from docs/cli/plugins.md byte-for-byte as the `user` plugin.
    let lua = scratchpad_lua_from_docs();
    let pushed = expect(
        &mut control,
        session(S::SetPlugins(proto::session_request::SetPlugins {
            plugins: vec![crate::pushed_plugins::init_lua(lua)],
            settings_json: String::new(),
            pushed_by: "scratchpad test".into(),
            ..proto::session_request::SetPlugins::default()
        })),
        proto::Outcome::Done,
    );
    let _ = pushed;
    plugins_settled(&mut control, "user");

    let mut client = local.api();
    let run_toggle = |client: &mut Api, caller_pane: &str| -> String {
        let asked = client.ask(api::request::Request::Plugin(api::PluginRequest {
            request: Some(api::plugin_request::Request::RunAction(api::RunPluginAction {
                action: "user.scratchpad".into(),
                caller_pane: Some(caller_pane.into()),
                ..Default::default()
            })),
        }));
        assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
        let Some(api::answer::Detail::PluginActionOutcome(ran)) = asked.answer.detail else {
            panic!("expected PluginActionOutcome detail, got {:?}", asked.answer);
        };
        assert_eq!(ran.exit, 0, "{ran:?}");
        ran.stdout.trim().to_string()
    };

    // 1. First toggle from local pane creates a quiet window-scoped scratchpad and focuses it.
    assert_eq!(run_toggle(&mut client, "local-a"), "shown");
    let snap = get(&mut control);
    assert_eq!(snap.windows[0].floating.len(), 1);
    let scratch_1 = snap.windows[0].floating[0].pane_id.clone();
    assert!(!snap.windows[0].floating[0].minimized);
    assert_eq!(snap.windows[0].focused_float.as_deref(), Some(scratch_1.as_str()));
    assert_eq!(eval(&mut control, "return zeno.pane.focused().pane"), scratch_1);
    let local_snap = snapshot(&mut control);
    let scratch_rec = local_snap.panes.iter().find(|p| p.pane == scratch_1).unwrap();
    assert!(scratch_rec.quiet);
    assert_eq!(scratch_rec.name.as_deref(), Some("scratchpad"));

    // 2. Switch active tab to remote tab t2; scratchpad remains floating on window-1.
    expect(
        &mut control,
        asking(Ask::ShowTab(workspace_request::ShowTab {
            window_id: "window-1".into(),
            tab: "t2".into(),
        })),
        proto::Outcome::Done,
    );
    assert_eq!(get(&mut control).windows[0].floating[0].pane_id, scratch_1);

    // 3. Toggle from remote pane far-a minimizes the scratchpad.
    assert_eq!(run_toggle(&mut client, "far-a"), "hidden");
    let snap = get(&mut control);
    assert!(snap.windows[0].floating[0].minimized);
    assert!(snap.windows[0].focused_float.is_none());

    // 4. Toggle again from remote pane far-a restores and focuses it.
    assert_eq!(run_toggle(&mut client, "far-a"), "shown");
    let snap = get(&mut control);
    assert!(!snap.windows[0].floating[0].minimized);
    assert_eq!(snap.windows[0].focused_float.as_deref(), Some(scratch_1.as_str()));

    // 5. Close the scratchpad pane and toggle again: a fresh scratchpad is created.
    expect(
        &mut control,
        pane(proto::pane_request::Request::Close(proto::pane_request::Close {
            pane: scratch_1.clone(),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
    assert!(get(&mut control).windows[0].floating.is_empty());

    assert_eq!(run_toggle(&mut client, "far-a"), "shown");
    let snap = get(&mut control);
    assert_eq!(snap.windows[0].floating.len(), 1);
    let scratch_2 = snap.windows[0].floating[0].pane_id.clone();
    assert_ne!(scratch_2, scratch_1);
    assert!(!snap.windows[0].floating[0].minimized);
    assert_eq!(snap.windows[0].focused_float.as_deref(), Some(scratch_2.as_str()));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies unfloat without destination, guards, and error messages"
)]
fn unfloating_without_destination_restores_original_tab_and_guards_and_messages_hold() {
    use api::workspace_request::{self as request, change::Request as Verb};
    use api::workspace_snapshot::Bounds;

    let daemon = workstation();
    let mut control = daemon.connect();
    make(&mut control, create("local-a", in_new_tab("t1")));
    make(&mut control, create("local-b", beside("local-a", proto::Side::Right)));
    put(&mut control, "window-1", &["t1"]);
    expect(
        &mut control,
        asking(Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-1".into() })),
        proto::Outcome::Done,
    );
    let mut client = daemon.api();
    let rect =
        Bounds { x_fraction: 0.125, y_fraction: 0.125, width_fraction: 0.5, height_fraction: 0.5 };

    // 1. Float one of two tiles over window-1, then unfloat with NO destination: must return to t1
    //    without adding a ghost hidden tab to window-1.
    let floated = workspace_verb(
        &mut client,
        "float-tile",
        Verb::PaneMove(request::PaneMove {
            pane: "local-b".into(),
            floating: Some(true),
            scope: Some("window".into()),
            rect: Some(rect),
            ..Default::default()
        }),
    );
    assert_eq!(floated.outcome(), api::Outcome::Done, "{:?}", floated.answer);

    // Moving a window float with tab + rect but without floating = true explains scope = "tab".
    let scope_msg = workspace_verb(
        &mut client,
        "window-to-tab-no-flag",
        Verb::PaneMove(request::PaneMove {
            pane: "local-b".into(),
            tab: Some("t1".into()),
            rect: Some(rect),
            ..Default::default()
        }),
    );
    assert_eq!(scope_msg.outcome(), api::Outcome::Refused, "{:?}", scope_msg.answer);
    assert!(
        scope_msg.answer.reason.contains("floats over a window")
            && scope_msg.answer.reason.contains("scope = \"tab\""),
        "{:?}",
        scope_msg.answer
    );

    let tiled = workspace_verb(
        &mut client,
        "unfloat-no-dest",
        Verb::PaneMove(request::PaneMove {
            pane: "local-b".into(),
            floating: Some(false),
            ..Default::default()
        }),
    );
    assert_eq!(tiled.outcome(), api::Outcome::Done, "{:?}", tiled.answer);
    let ws = get(&mut control);
    assert!(ws.windows[0].floating.is_empty());
    assert_eq!(tabs_of(&ws, "window-1"), ["t1"], "must not add a closed hidden tab to window-1");
    assert_eq!(tiled_tab_of(&snapshot(&mut control), "local-b"), Some("t1"));

    // 2. Float local-b over t1 (tab float), then promote to window float, then unfloat with NO
    //    destination: floating = false must leave it tiled in t1, not a tab float.
    let tab_float = workspace_verb(
        &mut client,
        "float-over-t1",
        Verb::PaneMove(request::PaneMove {
            pane: "local-b".into(),
            floating: Some(true),
            scope: Some("tab".into()),
            rect: Some(rect),
            ..Default::default()
        }),
    );
    assert_eq!(tab_float.outcome(), api::Outcome::Done, "{:?}", tab_float.answer);
    let promote = workspace_verb(
        &mut client,
        "promote-to-win",
        Verb::PaneMove(request::PaneMove {
            pane: "local-b".into(),
            floating: Some(true),
            scope: Some("window".into()),
            rect: Some(rect),
            ..Default::default()
        }),
    );
    assert_eq!(promote.outcome(), api::Outcome::Done, "{:?}", promote.answer);
    let unfloat = workspace_verb(
        &mut client,
        "unfloat-promoted-no-dest",
        Verb::PaneMove(request::PaneMove {
            pane: "local-b".into(),
            floating: Some(false),
            ..Default::default()
        }),
    );
    assert_eq!(unfloat.outcome(), api::Outcome::Done, "{:?}", unfloat.answer);
    let snap = snapshot(&mut control);
    let t1 = snap.tabs.iter().find(|t| t.tab == "t1").unwrap();
    assert!(t1.floating.as_ref().is_none_or(|f| f.panes.is_empty()));
    assert_eq!(tiled_tab_of(&snap, "local-b"), Some("t1"));

    // 3. Guards on placed pane.new are enforced rather than ignored.
    let before_panes = snapshot(&mut control).panes.len();
    let guarded = eval(
        &mut control,
        r"
local r = zeno.pane.new{
  operation = 'guarded-new',
  helper_of = 'local-a',
  floating = true,
  scope = 'window',
  expect = { session = 'not-this-session' },
  await = true,
}
return { outcome = r.outcome, reason = r.reason, guard = r.guard }
",
    );
    assert_eq!(guarded["outcome"], "refused", "{guarded}");
    assert_eq!(guarded["guard"], "session", "{guarded}");
    assert_eq!(snapshot(&mut control).panes.len(), before_panes);
}

/// A tab `one` holding two tiles side by side, in the only window.
pub(crate) fn a_window_with_two_tiles() -> (Daemon, Control) {
    let daemon = workstation();
    let mut control = daemon.connect();
    make(&mut control, create("pane-of-one", in_new_tab("one")));
    make(&mut control, create("other-in-one", beside("pane-of-one", proto::Side::Right)));
    put(&mut control, "window-1", &["one"]);
    (daemon, control)
}

/// Runs `changes`, a Lua list of batch changes, awaiting how the batch ended.
pub(crate) fn batch(control: &mut Control, operation: &str, changes: &str) -> serde_json::Value {
    eval(
        control,
        &format!(
            "local r = zeno.workspace.batch({changes}, {{ operation = '{operation}', await = true }})
             return {{ outcome = r.outcome, reason = r.reason or '', message = r.message or '' }}"
        ),
    )
}

#[test]
fn a_window_sidebar_is_read_and_set_through_lua() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    assert_eq!(
        eval(
            &mut control,
            "local w = zeno.windows()[1] return { w.sidebar, w.sidebar_width_points }"
        ),
        serde_json::json!([true, 200.0])
    );
    let set = eval(
        &mut control,
        "local r = zeno.window.set_sidebar('window-1', false,
           { width_points = 1000, operation = 'hide', await = true })
         return { r.outcome, r.already or false }",
    );
    assert_eq!(set, serde_json::json!(["done", false]));
    let chrome = get(&mut control).windows[0].presentation.clone().unwrap();
    assert!(!chrome.sidebar);
    assert_eq!(chrome.sidebar_width_points.to_bits(), 480.0_f64.to_bits(), "held to the limit");
    assert_eq!(
        eval(
            &mut control,
            "local w = zeno.windows()[1] return { w.sidebar, w.sidebar_width_points }"
        ),
        serde_json::json!([false, 480.0])
    );
    let again = eval(
        &mut control,
        "local r = zeno.window.set_sidebar('window-1', false, { operation = 'hide-again', await = true })
         return { r.outcome, r.already or false }",
    );
    assert_eq!(again, serde_json::json!(["done", true]));
}

#[test]
fn a_batch_writes_its_workspace_changes_in_one_commit() {
    let (daemon, mut control) = a_window_with_two_tiles();
    let mut watcher = daemon.connect();
    expect(&mut watcher, subscribe_request(), proto::Outcome::Done);
    let before = get(&mut control);

    let ended = batch(
        &mut control,
        "pop-out",
        "{
           { 'tab.zoom', 'one', panes = { 'other-in-one' } },
           { 'window.set_frame', 'window-1', frame = { x = 10, y = 30, w = 1600, h = 1000 } },
           { 'window.set_sidebar', 'window-1', shown = false },
           { 'tab.focus', 'one' },
         }",
    );
    let after = get(&mut control);
    if !cfg!(target_os = "macos") {
        // A platform that cannot place windows refuses the frame, and so the whole batch: the
        // zoom before it never happened.
        assert_eq!(ended["outcome"], "refused", "{ended}");
        assert!(ended["message"].as_str().unwrap().starts_with("change 2 (window.set_frame)"));
        assert_eq!(after, before);
        assert_eq!(
            eval(&mut control, "return zeno.tabs('window-1')[1].zoomed"),
            serde_json::json!([])
        );
        return;
    }
    assert_eq!(ended["outcome"], "done", "{ended}");
    assert_eq!(
        eval(&mut control, "return zeno.tab.active().zoomed"),
        serde_json::json!(["other-in-one"])
    );
    let chrome = after.windows[0].presentation.clone().unwrap();
    assert!(!chrome.sidebar);
    assert_eq!(chrome.frame.unwrap().width_points.to_bits(), 1600.0_f64.to_bits());

    // The frame and the sidebar arrive in one workspace, which a window lays out once.
    let heard = events_until(&mut watcher, "the batch's workspace", |events| {
        workspace_events(events).last() == Some(&after.workspace_rev)
    });
    let revisions: Vec<_> =
        workspace_events(&heard).into_iter().filter(|rev| *rev > before.workspace_rev).collect();
    assert_eq!(revisions, [after.workspace_rev], "one commit for the window's own state");
}

#[test]
fn a_batch_with_one_bad_change_changes_nothing() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    let before = get(&mut control);

    let missing_window = batch(
        &mut control,
        "missing-window",
        "{
           { 'tab.zoom', 'one', panes = { 'other-in-one' } },
           { 'window.set_sidebar', 'window-9', shown = false },
         }",
    );
    assert_eq!(missing_window["outcome"], "refused", "{missing_window}");
    assert_eq!(missing_window["reason"], "no_window");
    assert!(
        missing_window["message"].as_str().unwrap().starts_with("change 2 (window.set_sidebar)"),
        "{missing_window}"
    );

    let not_tiled = batch(
        &mut control,
        "not-tiled",
        "{
           { 'window.set_sidebar', 'window-1', shown = false },
           { 'tab.zoom', 'one', panes = { 'not-a-pane' } },
         }",
    );
    assert_eq!(not_tiled["outcome"], "refused", "{not_tiled}");
    assert_eq!(
        not_tiled["message"], "change 2 (tab.zoom): pane not-a-pane is not tiled in tab one",
        "{not_tiled}"
    );

    let missing_pane = batch(
        &mut control,
        "missing-pane",
        "{
           { 'tab.zoom', 'one', panes = { 'other-in-one' } },
           { 'pane.focus', 'nobody' },
         }",
    );
    assert_eq!(missing_pane["outcome"], "refused", "{missing_pane}");
    assert_eq!(missing_pane["reason"], "no_pane");

    let tiled_bounds = batch(
        &mut control,
        "tiled-bounds",
        "{
           { 'window.set_sidebar', 'window-1', shown = false },
           { 'pane.set_rect', 'other-in-one', rect = { x = 0.1, y = 0.1, w = 0.5, h = 0.5 } },
         }",
    );
    assert_eq!(
        tiled_bounds["message"], "change 2 (pane.set_rect): pane other-in-one is not floating",
        "{tiled_bounds}"
    );

    let bad_color = batch(
        &mut control,
        "bad-color",
        "{ { 'window.set_sidebar', 'window-1', shown = false }, { 'tab.color', 'one', color = 'mauve' } }",
    );
    assert_eq!(bad_color["outcome"], "refused", "{bad_color}");
    assert!(bad_color["message"].as_str().unwrap().starts_with("change 2 (tab.color)"));

    assert_eq!(get(&mut control), before);
    assert_eq!(eval(&mut control, "return zeno.tabs('window-1')[1].zoomed"), serde_json::json!([]));
}

#[test]
fn a_batch_that_fails_after_a_change_took_effect_ends_as_having_acted() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    make(&mut control, create("pane-of-two", in_new_tab("two")));
    put(&mut control, "window-1", &["one", "two"]);

    // The move takes the pane out of tab one, so the zoom after it finds no such tile there.
    let ended = batch(
        &mut control,
        "move-then-zoom",
        "{
           { 'pane.move', 'other-in-one', tab = 'two', split = 'right' },
           { 'tab.zoom', 'one', panes = { 'other-in-one' } },
         }",
    );
    assert_eq!(ended["outcome"], "unknown", "{ended}");
    assert_eq!(ended["reason"], "interrupted");
    let message = ended["message"].as_str().unwrap();
    assert!(message.starts_with("change 2 (tab.zoom)"), "{message}");
    assert!(message.ends_with("the changes before it took effect"), "{message}");
}

#[test]
fn a_plugin_on_a_linked_machine_batches_the_workstations_windows() {
    let local = workstation();
    let remote = daemon();
    let mut home = local.connect();
    let mut remote_control = remote.connect();
    put(&mut home, "window-1", &[]);
    let mut near_log = following(&local);
    let _link = link_to_workstation(&local, &remote, &mut near_log);

    let refused = batch(
        &mut remote_control,
        "far-missing",
        "{ { 'window.set_sidebar', 'window-1', shown = false }, { 'window.focus', 'window-9' } }",
    );
    assert_eq!(refused["outcome"], "refused", "{refused}");
    assert!(refused["message"].as_str().unwrap().starts_with("change 2 (window.focus)"));
    assert!(get(&mut home).windows[0].presentation.as_ref().unwrap().sidebar);

    let ended = batch(
        &mut remote_control,
        "far-hide",
        "{ { 'window.set_sidebar', 'window-1', shown = false, width_points = 300 },
           { 'window.focus', 'window-1' } }",
    );
    assert_eq!(ended["outcome"], "done", "{ended}");
    let now = get(&mut home);
    let chrome = now.windows[0].presentation.as_ref().unwrap();
    assert!(!chrome.sidebar);
    assert_eq!(chrome.sidebar_width_points.to_bits(), 300.0_f64.to_bits());
    assert_eq!(now.focused_window.as_deref(), Some("window-1"));
}

/// How a verb called in Lua ended, as its outcome, its reason and whether it was already so.
fn ended(control: &mut Control, call: &str) -> serde_json::Value {
    eval(
        control,
        &format!("local r = {call} return {{ r.outcome, r.reason or '', r.already or false }}"),
    )
}

fn hidden_tabs(control: &mut Control) -> Vec<String> {
    let tabs = snapshot(control).tabs;
    tabs.into_iter().filter(|tab| tab.hidden).map(|tab| tab.tab).collect()
}

#[test]
fn a_hidden_tab_leaves_its_window_whole_with_its_panes_running() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    make(&mut control, create("pane-of-two", in_new_tab("two")));
    put(&mut control, "window-1", &["one", "two"]);

    let hide = "zeno.tab.hide('one', { operation = 'hide', await = true })";
    assert_eq!(ended(&mut control, hide), serde_json::json!(["done", "", false]));
    let now = get(&mut control);
    assert_eq!(tabs_of(&now, "window-1"), ["two"]);
    assert_eq!(now.windows[0].active_tab.as_deref(), Some("two"));
    assert_eq!(hidden_tabs(&mut control), ["one"]);
    assert_eq!(snapshot(&mut control).panes.len(), 3);

    let again = "zeno.tab.hide('one', { operation = 'hide-again', await = true })";
    assert_eq!(ended(&mut control, again), serde_json::json!(["done", "", true]));
    assert_eq!(get(&mut control), now);
    let missing = "zeno.tab.hide('nowhere', { operation = 'hide-missing', await = true })";
    assert_eq!(ended(&mut control, missing), serde_json::json!(["refused", "no_tab", false]));

    let show = "zeno.pane.show('pane-of-one', { operation = 'show', await = true })";
    assert_eq!(ended(&mut control, show), serde_json::json!(["done", "", false]));
    assert!(hidden_tabs(&mut control).is_empty());
    let one = snapshot(&mut control).tabs.into_iter().find(|tab| tab.tab == "one").unwrap();
    assert!(
        ["pane-of-one", "other-in-one"]
            .iter()
            .all(|pane| node_contains_pane(one.root.as_ref().unwrap(), pane))
    );
}

/// A workstation holding tab `one` and a linked daemon holding tab `two`, both in its window.
/// `peers_speak` is the protocol each takes the other to speak, when not its own.
fn a_window_over_two_daemons(peers_speak: Option<&str>) -> (Daemon, Daemon, Control, Control) {
    let speaks = peers_speak.map(|speaks| ("ZENO_DAEMON_PEERS_SPEAK", speaks));
    let local = workstation_with(speaks.as_slice());
    let remote = daemon_with(speaks.as_slice());
    let (mut control, mut far) = (local.connect(), remote.connect());
    make(&mut control, create("pane-of-one", in_new_tab("one")));
    make(&mut far, create("pane-of-two", in_new_tab("two")));
    let mut window = window("window-1", &["one", "two"]);
    window.tabs[1].regions[0].daemon = "far".into();
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(window) })),
        proto::Outcome::Done,
    );
    (local, remote, control, far)
}

fn hear_of_pane(events: &mut Api, pane: &str) {
    events.event_matching("the linked pane", |event| {
        matches!(&event.event, Some(api::event::Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|held| held.pane == pane))
    });
}

#[test]
fn a_tab_spanning_machines_is_hidden_on_all_of_them_or_none() {
    let (local, remote, mut control, mut far) = a_window_over_two_daemons(None);
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let (mut near_log, mut far_log) = (following(&local), following(&remote));
    let link = crate::linked::link(&local, &remote, &mut near_log, 1);
    crate::linked::wait_for_links(&mut far_log, 1);
    hear_of_pane(&mut events, "pane-of-two");
    let joined = "zeno.pane.move('pane-of-two', { tab = 'one', operation = 'join', await = true })";
    assert_eq!(ended(&mut control, joined), serde_json::json!(["done", "", false]));

    crate::linked::cut(link, &mut near_log, &mut far_log, 1);
    let before = get(&mut control);
    let unreached = "zeno.tab.hide('one', { operation = 'unreached', await = true })";
    assert_eq!(
        ended(&mut control, unreached),
        serde_json::json!(["refused", "unreachable", false])
    );
    assert_eq!(get(&mut control), before);
    assert!(hidden_tabs(&mut control).is_empty() && hidden_tabs(&mut far).is_empty());

    let _link = crate::linked::link(&local, &remote, &mut near_log, 2);
    crate::linked::wait_for_links(&mut far_log, 2);
    // Asked of the linked machine, whose workstation hides both parts.
    let hide = "zeno.tab.hide('one', { operation = 'hide', await = true })";
    assert_eq!(ended(&mut far, hide), serde_json::json!(["done", "", false]));
    assert_eq!(hidden_tabs(&mut control), ["one"]);
    assert_eq!(hidden_tabs(&mut far), ["one"]);
    assert!(!tabs_of(&get(&mut control), "window-1").contains(&"one".to_string()));
    assert_eq!(snapshot(&mut far).panes.len(), 1);
}

#[test]
fn a_tab_on_a_daemon_too_old_to_hide_it_stays_shown() {
    let (local, remote, mut control, mut far) = a_window_over_two_daemons(Some("1.27"));
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    let before = get(&mut control);

    let hide = "zeno.tab.hide('two', { operation = 'hide', await = true })";
    assert_eq!(ended(&mut control, hide), serde_json::json!(["refused", "peer_too_old", false]));
    let batched = batch(
        &mut control,
        "batched",
        "{ { 'window.set_sidebar', 'window-1', shown = false }, { 'tab.hide', 'two' } }",
    );
    assert_eq!(batched["reason"], "peer_too_old", "{batched}");
    let asked_from_there = "zeno.tab.hide('one', { operation = 'from-there', await = true })";
    assert_eq!(
        ended(&mut far, asked_from_there),
        serde_json::json!(["refused", "peer_too_old", false])
    );
    assert_eq!(get(&mut control), before);
    assert!(hidden_tabs(&mut far).is_empty() && hidden_tabs(&mut control).is_empty());
}

#[test]
fn a_batch_hides_a_tab_and_refuses_later_changes_to_it() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    make(&mut control, create("pane-of-two", in_new_tab("two")));
    put(&mut control, "window-1", &["one", "two"]);
    let before = get(&mut control);

    for (index, later) in [
        "{ 'tab.focus', 'one' }",
        "{ 'tab.rename', 'one', name = 'gone' }",
        "{ 'tab.hide', 'one' }",
        "{ 'tab.reorder', 'two', placement = { after = 'one' } }",
        "{ 'pane.focus', 'other-in-one' }",
        "{ 'pane.move', 'pane-of-two', tab = 'one' }",
    ]
    .iter()
    .enumerate()
    {
        let changes = format!("{{ {{ 'tab.hide', 'one' }}, {later} }}");
        let refused = batch(&mut control, &format!("naming-{index}"), &changes);
        assert_eq!(refused["outcome"], "refused", "{later}: {refused}");
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains("an earlier change of the batch hides"), "{later}: {message}");
        assert!(message.starts_with("change 2 ("), "{later}: {message}");
    }
    assert_eq!(get(&mut control), before);
    assert!(hidden_tabs(&mut control).is_empty());

    // The guard is about the tab being hidden, which holds no keyboard once it is.
    let ended = eval(
        &mut control,
        "local r = zeno.workspace.batch({
           { 'tab.hide', 'one' },
           { 'tab.focus', 'two' },
           { 'window.set_sidebar', 'window-1', shown = false },
         }, { operation = 'hide-then-focus', await = true, expect = { harness = false } })
         return { r.outcome, r.message or '' }",
    );
    assert_eq!(ended, serde_json::json!(["done", ""]));
    let now = get(&mut control);
    assert_eq!(tabs_of(&now, "window-1"), ["two"]);
    assert!(!now.windows[0].presentation.as_ref().unwrap().sidebar);
    assert_eq!(hidden_tabs(&mut control), ["one"]);
}

#[test]
fn a_pane_is_sized_by_points_and_by_steps_on_either_machine() {
    let (local, remote, mut control, mut far) = a_window_over_two_daemons(None);
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    hear_of_pane(&mut events, "pane-of-two");
    let mut sized = |pane: &str, size: &str, operation: &str| {
        let call = format!(
            "zeno.pane.set_font_size('{pane}', {size}, {{ operation = '{operation}', await = true }})"
        );
        let went = ended(&mut control, &call);
        (went, eval(&mut control, &format!("return zeno.pane.font_size('{pane}') or 'none'")))
    };
    let done = serde_json::json!(["done", "", false]);
    let already = serde_json::json!(["done", "", true]);

    assert_eq!(sized("pane-of-one", "5", "five"), (done.clone(), 5.into()));
    assert_eq!(sized("pane-of-one", "5", "five-again"), (already, 5.into()));
    assert_eq!(sized("pane-of-one", "'smaller'", "smaller"), (done.clone(), 4.into()));
    assert_eq!(sized("pane-of-one", "-500", "far-down"), (done.clone(), (-64).into()));
    assert_eq!(sized("pane-of-two", "'larger'", "larger"), (done.clone(), 1.into()));
    assert_eq!(sized("pane-of-one", "'reset'", "reset"), (done.clone(), 0.into()));
    assert_eq!(sized("nobody", "2", "nobody").0[1], "no_pane");
    assert_eq!(eval(&mut control, "return zeno.pane.font_size('nobody') == nil"), true);

    let from_there =
        "zeno.pane.set_font_size('pane-of-two', 9, { operation = 'there', await = true })";
    assert_eq!(ended(&mut far, from_there), done);
    let held = get(&mut control).font_sizes;
    assert_eq!(
        held,
        [wire::FontSize { daemon: "far".into(), pane: "pane-of-two".into(), offset_points: 9 }]
    );
    assert_eq!(eval(&mut far, "return zeno.pane.font_size('pane-of-two') == nil"), true);

    let batched = batch(
        &mut control,
        "batched",
        "{ { 'pane.set_font_size', 'pane-of-one', size = 3 },
           { 'pane.set_font_size', 'pane-of-two', size = 'reset' } }",
    );
    assert_eq!(batched["outcome"], "done", "{batched}");
    let held = get(&mut control).font_sizes;
    assert_eq!(held.iter().map(|size| size.offset_points).collect::<Vec<_>>(), [3]);
}

#[test]
fn a_font_size_request_naming_no_size_is_refused() {
    use api::workspace_request::{PaneSetFontSize, change::Request as Verb, pane_set_font_size};

    let (daemon, mut control) = a_window_with_two_tiles();
    let before = get(&mut control);
    for (operation, size) in
        [("none", None), ("bigger", Some(pane_set_font_size::Size::Step("bigger".into())))]
    {
        let asked = Verb::PaneSetFontSize(PaneSetFontSize { pane: "pane-of-one".into(), size });
        let refused = workspace_verb(&mut daemon.api(), operation, asked);
        assert_eq!(refused.outcome(), api::Outcome::Refused);
        assert!(refused.answer.reason.contains("larger, smaller, reset"), "{:?}", refused.answer);
    }
    assert_eq!(get(&mut control), before);
}

/// How a reopen ended, with the pane and callsign it says it brought back.
fn reopening(control: &mut Control, pane: &str, opts: &str) -> serde_json::Value {
    eval(
        control,
        &format!(
            "local r = zeno.pane.reopen('{pane}', {{ await = true, {opts} }})
             return {{ r.outcome, r.reason or '', r.pane or '', r.callsign or '' }}"
        ),
    )
}

fn callsign_of(control: &mut Control, pane: &str) -> String {
    let panes = snapshot(control).panes;
    panes.into_iter().find(|held| held.pane == pane).unwrap().callsign.unwrap()
}

fn hear_of_closing(events: &mut Api, pane: &str) {
    events.event_matching("the linked pane closing", |event| {
        matches!(&event.event, Some(api::event::Event::PaneClosed(closed)) if closed.pane == pane)
    });
}

#[test]
fn a_plugin_reopens_a_pane_by_its_callsign_and_leaves_the_keyboard_alone() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    let callsign = callsign_of(&mut control, "other-in-one");
    crate::reopen::close(&mut control, "other-in-one");
    let before = get(&mut control);

    let twice = eval(
        &mut control,
        &format!(
            "local said = {{}}
             for time = 1, 2 do
               local r = zeno.pane.reopen('{callsign}', {{ operation = 'back', await = true }})
               said[time] = {{ r.outcome, r.pane, r.callsign, r.already or false }}
             end
             return said"
        ),
    );
    let said = |already: bool| serde_json::json!(["done", "other-in-one", callsign, already]);
    assert_eq!(twice, serde_json::json!([said(false), said(true)]));
    assert_eq!(callsign_of(&mut control, "other-in-one"), callsign);
    assert_eq!(get(&mut control), before);

    let open = reopening(&mut control, "other-in-one", "operation = 'open'");
    assert_eq!(open[1], "no_pane", "{open}");
}

#[test]
fn a_pane_past_its_time_is_not_reopened() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    crate::reopen::set_reopen_closed(&mut control, 0);
    crate::reopen::close(&mut control, "other-in-one");
    let gone = reopening(&mut control, "other-in-one", "focus = true");
    assert_eq!(gone, serde_json::json!(["refused", "no_pane", "", ""]));
}

#[test]
fn a_reopen_with_focus_brings_a_hidden_tab_back_to_the_window() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    make(&mut control, create("pane-of-two", in_new_tab("two")));
    put(&mut control, "window-1", &["one", "two"]);
    let hide = "zeno.tab.hide('one', { operation = 'hide', await = true })";
    assert_eq!(ended(&mut control, hide)[0], "done");
    crate::reopen::close(&mut control, "other-in-one");

    let back = reopening(&mut control, "other-in-one", "focus = true");
    assert_eq!(back[0], "done", "{back}");
    let now = get(&mut control);
    assert_eq!(now.windows[0].active_tab.as_deref(), Some("one"));
    let one = now.windows[0].tabs.iter().find(|tab| tab.id == "one").unwrap();
    assert_eq!(one.regions[0].pane.as_deref(), Some("other-in-one"));
    assert!(hidden_tabs(&mut control).is_empty());
}

#[test]
fn a_pane_reopens_on_the_machine_it_closed_on_and_takes_the_keyboard_when_asked() {
    let (local, remote, mut control, mut far) = a_window_over_two_daemons(None);
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    hear_of_pane(&mut events, "pane-of-two");

    crate::reopen::close(&mut far, "pane-of-two");
    hear_of_closing(&mut events, "pane-of-two");
    let back = reopening(&mut control, "pane-of-two", "operation = 'plain'");
    assert_eq!(back[0], "done", "{back}");
    assert_eq!(snapshot(&mut far).panes.len(), 1);

    crate::reopen::close(&mut far, "pane-of-two");
    let back = reopening(&mut control, "pane-of-two", "machine = 'far', focus = true");
    assert_eq!(back[0], "done", "{back}");
    let focused = |control: &mut Control, pane: &str| {
        let window = get(control).windows.remove(0);
        let active = window.active_tab.unwrap();
        let tab = window.tabs.into_iter().find(|tab| tab.id == active).unwrap();
        assert_eq!(tab.regions[0].pane.as_deref(), Some(pane));
    };
    focused(&mut control, "pane-of-two");

    // Asked of the linked machine, which keeps no window.
    let focus = "zeno.tab.focus('one', { operation = 'focus', await = true })";
    assert_eq!(ended(&mut control, focus)[0], "done");
    crate::reopen::close(&mut far, "pane-of-two");
    let callsign = back[3].as_str().unwrap().to_string();
    let back = reopening(&mut far, &callsign, "focus = true");
    assert_eq!(back, serde_json::json!(["done", "", "pane-of-two", callsign]));
    focused(&mut control, "pane-of-two");

    let nowhere = reopening(&mut control, "pane-of-two", "machine = 'nowhere', focus = true");
    assert_eq!(nowhere[1], "unreachable", "{nowhere}");
}

#[test]
fn closed_panes_are_listed_newest_first_across_machines_and_reopen_as_listed() {
    use api::pane_request::Request as OnPane;

    let (local, remote, mut control, mut far) = a_window_over_two_daemons(None);
    make(&mut control, create("near", beside("pane-of-one", proto::Side::Right)));
    make(&mut far, create("before", beside("pane-of-two", proto::Side::Right)));
    make(&mut far, create("live", beside("pane-of-two", proto::Side::Right)));
    let far_callsign = callsign_of(&mut far, "live");
    crate::reopen::close(&mut far, "before");
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    hear_of_pane(&mut events, "live");
    crate::reopen::close(&mut control, "near");
    // Two panes closed in the same millisecond are listed in either order.
    std::thread::sleep(std::time::Duration::from_millis(2));
    crate::reopen::close(&mut far, "live");
    hear_of_closing(&mut events, "live");

    let listed = eval(
        &mut control,
        "local rows = {}
         for at, row in ipairs(zeno.pane.reopenable()) do
           rows[at] = { row.pane, row.owned, row.callsign ~= nil,
             row.reopen_until_ms > row.closed_at_ms, zeno.pane.lifecycle(row.pane) }
         end
         return rows",
    );
    let row = |pane: &str, owned: bool| serde_json::json!([pane, owned, true, true, "closed"]);
    assert_eq!(
        listed,
        serde_json::json!([row("live", false), row("near", true), row("before", false)])
    );

    let list = || {
        api::request::Request::Pane(api::PaneRequest {
            request: Some(OnPane::Reopenable(api::ListReopenable {})),
        })
    };
    let answered = local.api().ask(list());
    let Some(api::answer::Detail::Reopenable(rows)) = answered.answer.detail else {
        panic!("{:?}", answered.answer)
    };
    let panes: Vec<_> = rows.panes.iter().map(|row| row.pane.as_str()).collect();
    assert_eq!(panes, ["live", "near", "before"]);
    assert_eq!(rows.panes[0].callsign.as_deref(), Some(far_callsign.as_str()));
    assert_ne!(rows.panes[0].source, rows.panes[1].source);

    let back = reopening(&mut control, &far_callsign, "operation = 'by-callsign'");
    assert_eq!(back, serde_json::json!(["done", "", "live", far_callsign]));
    let as_listed = eval(
        &mut control,
        "for _, row in ipairs(zeno.pane.reopenable()) do
           if row.pane == 'before' then
             local r = zeno.pane.reopen(row, { operation = 'as-listed', await = true })
             return { r.outcome, r.pane }
           end
         end",
    );
    assert_eq!(as_listed, serde_json::json!(["done", "before"]));
    assert_eq!(snapshot(&mut far).panes.len(), 3);
}

#[test]
fn a_daemon_too_old_to_reopen_for_another_is_left_alone() {
    let (local, remote, mut control, mut far) = a_window_over_two_daemons(Some("1.27"));
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    hear_of_pane(&mut events, "pane-of-two");
    crate::reopen::close(&mut far, "pane-of-two");
    for opts in ["machine = 'far'", "machine = 'far', focus = true"] {
        let refused = reopening(&mut control, "pane-of-two", opts);
        assert_eq!(refused[1], "peer_too_old", "{opts}: {refused}");
    }
    assert!(snapshot(&mut far).panes.is_empty());
}

#[test]
fn a_batch_hides_a_tab_with_the_panes_its_own_moves_leave_there() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    make(&mut control, create("pane-of-two", in_new_tab("two")));
    put(&mut control, "window-1", &["one", "two"]);

    // A window's name means the tab it shows, which an earlier change of the batch may choose.
    for (index, first) in [
        "{ 'pane.move', 'pane-of-two', tab = 'one' }",
        "{ 'tab.focus', 'one' }, { 'pane.move', 'pane-of-two', window = 'window-1' }",
        "{ 'pane.focus', 'pane-of-one' }, { 'pane.move', 'pane-of-two', window = 'window-1' }",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            batch(&mut control, &format!("show-{index}"), "{ { 'tab.focus', 'two' } }")["reason"],
            ""
        );
        let into =
            format!("{{ {first}, {{ 'tab.hide', 'one' }}, {{ 'pane.focus', 'pane-of-two' }} }}");
        let refused = batch(&mut control, &format!("into-{index}"), &into);
        assert_eq!(refused["outcome"], "refused", "{first}: {refused}");
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains("an earlier change of the batch hides"), "{first}: {message}");
        assert!(hidden_tabs(&mut control).is_empty());
    }
    // Over its window the pane is in no tab, so only the last change is refused.
    let over = "{ { 'pane.move', 'other-in-one', floating = true, scope = 'window' },
                  { 'tab.hide', 'one' }, { 'pane.focus', 'other-in-one' },
                  { 'tab.focus', 'nowhere' } }";
    let refused = batch(&mut control, "over", over);
    assert!(refused["message"].as_str().unwrap().starts_with("change 4 ("), "{refused}");

    let out_of = "{ { 'pane.move', 'other-in-one', tab = 'two' }, { 'tab.hide', 'one' },
                    { 'pane.focus', 'other-in-one' } }";
    let done = batch(&mut control, "out-of", out_of);
    assert_eq!(done["outcome"], "done", "{done}");
    assert_eq!(hidden_tabs(&mut control), ["one"]);
    let held = snapshot(&mut control);
    assert_eq!(tiled_tab_of(&held, "other-in-one"), Some("two"));
}

#[test]
fn a_batch_follows_a_pane_it_tiles_out_of_its_window() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    make(&mut control, create("pane-of-two", in_new_tab("two")));
    make(&mut control, create("floats", in_new_tab("three")));
    put(&mut control, "window-1", &["one", "two", "three"]);
    let floated = "{ { 'pane.move', 'floats', floating = true, scope = 'window' },
                     { 'tab.focus', 'two' } }";
    let floated = batch(&mut control, "float", floated);
    assert_eq!(floated["outcome"], "done", "{floated}");
    let tiled = "{ { 'pane.move', 'floats', tab = 'one', floating = false },
                   { 'pane.focus', 'floats' },
                   { 'pane.move', 'pane-of-two', window = 'window-1' },
                   { 'tab.hide', 'one' }, { 'pane.focus', 'pane-of-two' } }";
    let refused = batch(&mut control, "tiled", tiled);
    assert_eq!(refused["outcome"], "refused", "{refused}");
    assert!(refused["message"].as_str().unwrap().starts_with("change 5 ("), "{refused}");
}

#[test]
fn a_batch_follows_a_pane_moved_onto_an_earlier_moved_pane() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    make(&mut control, create("pane-of-two", in_new_tab("two")));
    make(&mut control, create("pane-of-three", in_new_tab("three")));
    put(&mut control, "window-1", &["one", "two", "three"]);

    // Move `other-in-one` into tab `two`, then move `pane-of-three` onto `other-in-one`, hide
    // `two`, and focus `pane-of-three`. Preflight must resolve the anchor through the first move
    // and refuse the whole batch up front without applying anything.
    let hide_dest = "{ { 'pane.move', 'other-in-one', tab = 'two' },
                       { 'pane.move', 'pane-of-three', onto = 'other-in-one', split = 'right' },
                       { 'tab.hide', 'two' },
                       { 'pane.focus', 'pane-of-three' } }";
    let refused = batch(&mut control, "hide-dest", hide_dest);
    assert_eq!(refused["outcome"], "refused", "{refused}");
    assert!(refused["message"].as_str().unwrap().starts_with("change 4 ("), "{refused}");
    assert!(hidden_tabs(&mut control).is_empty());
    let held = snapshot(&mut control);
    assert_eq!(tiled_tab_of(&held, "other-in-one"), Some("one"));
    assert_eq!(tiled_tab_of(&held, "pane-of-three"), Some("three"));

    // Hiding `other-in-one`'s old tab (`one`) instead is valid because both moved panes sit in
    // `two` by the time `tab.hide` runs.
    let hide_origin = "{ { 'pane.move', 'other-in-one', tab = 'two' },
                         { 'pane.move', 'pane-of-three', onto = 'other-in-one', split = 'right' },
                         { 'tab.hide', 'one' },
                         { 'pane.focus', 'pane-of-three' } }";
    let done = batch(&mut control, "hide-origin", hide_origin);
    assert_eq!(done["outcome"], "done", "{done}");
    assert_eq!(hidden_tabs(&mut control), ["one"]);
    let held = snapshot(&mut control);
    assert_eq!(tiled_tab_of(&held, "other-in-one"), Some("two"));
    assert_eq!(tiled_tab_of(&held, "pane-of-three"), Some("two"));
}

/// How an adoption ended: its outcome, its reason, whether it was so already, and the helpers it
/// moved.
fn adopting(control: &mut Control, target: &str, parent: &str, opts: &str) -> serde_json::Value {
    eval(
        control,
        &format!(
            "local r = zeno.pane.adopt({target}, '{parent}', {{ await = true, {opts} }})
             local moved = table.concat(r.helpers or {{}}, ' ')
             return {{ r.outcome, r.reason or '', r.already or false, moved }}"
        ),
    )
}

fn helper_in_a_tab(control: &mut Control, pane: &str, parent: &str) {
    let made = proto::pane_request::Create {
        parent: Some(parent.to_string()),
        ..create(pane, in_new_tab(&format!("tab-of-{pane}")))
    };
    make(control, made);
}

fn parent_of(control: &mut Control, pane: &str) -> Option<String> {
    let panes = snapshot(control).panes;
    panes.into_iter().find(|held| held.pane == pane).unwrap().parent
}

#[test]
fn a_plugin_hands_a_helper_to_another_pane() {
    let (_daemon, mut control) = a_window_with_two_tiles();
    helper_in_a_tab(&mut control, "h1", "pane-of-one");
    helper_in_a_tab(&mut control, "h2", "h1");

    let twice = eval(
        &mut control,
        "local said = {}
         for time = 1, 2 do
           local r = zeno.pane.adopt('h1', 'other-in-one', { operation = 'once', await = true })
           said[time] = { r.outcome, r.already or false, r.pane, r.helpers[1], #r.helpers }
         end
         return said",
    );
    let said = |already: bool| serde_json::json!(["done", already, "h1", "h1", 1]);
    assert_eq!(twice, serde_json::json!([said(false), said(true)]));
    assert_eq!(parent_of(&mut control, "h1").as_deref(), Some("other-in-one"));

    let so = adopting(&mut control, "'h1'", "other-in-one", "operation = 'so'");
    assert_eq!(so, serde_json::json!(["done", "", true, ""]));
    for (target, parent, opts, reason) in [
        ("'pane-of-one'", "other-in-one", "", "cannot"),
        ("'h1'", "h1", "", "cannot"),
        ("'h1'", "h2", "", "cannot"),
        ("'h1'", "nobody", "", "no_pane"),
        ("'nobody'", "pane-of-one", "", "no_pane"),
        ("{ helpers_of = 'pane-of-one' }", "other-in-one", "", "cannot"),
        ("'h1'", "pane-of-one", "expect = { session = 'another' }", "guard"),
    ] {
        let refused = adopting(&mut control, target, parent, opts);
        assert_eq!(refused, serde_json::json!(["refused", reason, false, ""]), "{target} {parent}");
    }
    crate::reopen::close(&mut control, "pane-of-one");
    let closed = adopting(&mut control, "'h1'", "pane-of-one", "");
    assert_eq!(closed[1], "no_pane", "{closed}");
    assert_eq!(parent_of(&mut control, "h1").as_deref(), Some("other-in-one"));
}

#[test]
fn helpers_on_every_machine_are_handed_over_from_either_of_them() {
    let (local, remote, mut control, mut far) = a_window_over_two_daemons(None);
    helper_in_a_tab(&mut control, "near-helper", "pane-of-one");
    helper_in_a_tab(&mut far, "far-helper", "pane-of-one");
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    hear_of_pane(&mut events, "far-helper");

    let all = "{ helpers_of = 'pane-of-one' }";
    let moved = adopting(&mut control, all, "pane-of-two", "operation = 'out'");
    assert_eq!(moved, serde_json::json!(["done", "", false, "near-helper far-helper"]));
    let parents = |control: &mut Control, far: &mut Control| {
        [parent_of(control, "near-helper"), parent_of(far, "far-helper")].map(Option::unwrap)
    };
    assert_eq!(parents(&mut control, &mut far), ["pane-of-two", "pane-of-two"]);

    // Each machine sees one link of this loop, so only the workstation's check can refuse it.
    let onto_far = adopting(&mut control, "'near-helper'", "far-helper", "operation = 'chain'");
    assert_eq!(onto_far[0], "done", "{onto_far}");
    for (asked_of, operation) in [(&mut control, "near"), (&mut far, "far")] {
        let opts = format!("operation = 'loop-{operation}'");
        let looped = adopting(asked_of, "'far-helper'", "near-helper", &opts);
        assert_eq!(looped, serde_json::json!(["refused", "cannot", false, ""]), "{operation}");
    }

    // Asked of the machine that keeps no window.
    let back = adopting(&mut far, "'near-helper'", "pane-of-one", "operation = 'back'");
    assert_eq!(back, serde_json::json!(["done", "", false, "near-helper"]));
    assert_eq!(parents(&mut control, &mut far), ["pane-of-one", "pane-of-two"]);
}

#[test]
fn a_client_hands_over_helpers_and_hears_which() {
    use api::adopt_helpers::Whom;

    let (daemon, mut control) = a_window_with_two_tiles();
    helper_in_a_tab(&mut control, "h1", "pane-of-one");
    let mut client = daemon.api();
    let mut ask = |whom| {
        client.ask(api::request::Request::Pane(api::PaneRequest {
            request: Some(api::pane_request::Request::Adopt(api::AdoptHelpers {
                whom,
                parent: "other-in-one".into(),
                guards: None,
            })),
        }))
    };
    let adopted = |helpers: &[&str]| {
        let helpers = helpers.iter().map(|id| (*id).to_string()).collect();
        Some(api::answer::Detail::Adopted(api::AdoptedHelpers { helpers }))
    };
    let moved = ask(Some(Whom::HelpersOf("pane-of-one".into())));
    assert_eq!(moved.outcome(), api::Outcome::Done, "{:?}", moved.answer);
    assert_eq!(moved.answer.detail, adopted(&["h1"]));
    let so = ask(Some(Whom::Pane("h1".into())));
    assert_eq!(so.outcome(), api::Outcome::AlreadySo, "{:?}", so.answer);
    assert_eq!(so.answer.detail, adopted(&[]));
    let stray = ask(Some(Whom::Pane("pane-of-one".into())));
    assert_eq!(stray.outcome(), api::Outcome::Refused);
    assert!(stray.answer.reason.contains("is no helper"), "{:?}", stray.answer);
    assert_eq!(ask(None).answer.refusal(), api::Refusal::Invalid);
}

#[test]
fn no_helper_is_handed_over_when_one_is_on_a_machine_too_old_to_be_asked() {
    let (local, remote, mut control, mut far) = a_window_over_two_daemons(Some("1.27"));
    helper_in_a_tab(&mut control, "near-helper", "pane-of-one");
    helper_in_a_tab(&mut far, "far-helper", "pane-of-one");
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    hear_of_pane(&mut events, "far-helper");
    for asked_of in [&mut control, &mut far] {
        let refused = adopting(asked_of, "{ helpers_of = 'pane-of-one' }", "pane-of-two", "");
        assert_eq!(refused[1], "peer_too_old", "{refused}");
    }
    assert_eq!(parent_of(&mut control, "near-helper").as_deref(), Some("pane-of-one"));
    assert_eq!(parent_of(&mut far, "far-helper").as_deref(), Some("pane-of-one"));
}

#[test]
fn a_machine_that_stops_answering_leaves_an_adoption_unknown_and_names_what_moved() {
    let (local, remote, mut control, mut far) = a_window_over_two_daemons(None);
    helper_in_a_tab(&mut control, "near-helper", "pane-of-one");
    helper_in_a_tab(&mut far, "far-helper", "pane-of-one");
    make(&mut control, create("other", beside("pane-of-one", proto::Side::Right)));
    let called = callsign_of(&mut control, "near-helper");
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    hear_of_pane(&mut events, "far-helper");

    signal(remote.pid(), "STOP");
    let partly = eval(
        &mut control,
        "local r = zeno.pane.adopt({ helpers_of = 'pane-of-one' }, 'other', { await = true })
         return { r.outcome, r.reason, r.message }",
    );
    signal(remote.pid(), "CONT");
    assert_eq!(partly[0], "unknown", "{partly}");
    assert!(partly[2].as_str().unwrap().starts_with(&format!("handed over {called}, then")));
    assert_eq!(parent_of(&mut control, "near-helper").as_deref(), Some("other"));
}

#[test]
fn a_helper_given_to_a_parent_that_closes_meanwhile_is_an_orphan_on_its_own_machine() {
    let (local, remote, mut control, mut far) = a_window_over_two_daemons(None);
    helper_in_a_tab(&mut control, "near-helper", "pane-of-one");
    helper_in_a_tab(&mut far, "far-helper", "pane-of-one");
    make(&mut control, create("other", beside("pane-of-one", proto::Side::Right)));
    let mut events = local.api();
    events.subscribe(&[api::Topic::Panes]);
    let _link = link_to_workstation(&local, &remote, &mut following(&local));
    hear_of_pane(&mut events, "far-helper");

    signal(remote.pid(), "STOP");
    let mut asker = local.connect();
    let ended = std::thread::scope(|scope| {
        let all = "{ helpers_of = 'pane-of-one' }";
        let adoption = scope.spawn(move || adopting(&mut asker, all, "other", ""));
        events.event_matching("the near helper's new parent", |event| {
            matches!(&event.event, Some(api::event::Event::PaneChanged(changed))
            if changed.pane.as_ref().is_some_and(|held| {
                held.pane == "near-helper" && held.parent.as_deref() == Some("other")
            }))
        });
        crate::reopen::close(&mut control, "other");
        signal(remote.pid(), "CONT");
        adoption.join().unwrap()
    });
    assert_eq!(ended[0], "unknown", "{ended}");
    for (control, helper) in [(&mut control, "near-helper"), (&mut far, "far-helper")] {
        let held = snapshot(control).panes.into_iter().find(|held| held.pane == helper).unwrap();
        assert_eq!(held.parent.as_deref(), Some("other"));
        assert!(held.parent_closed && !held.quiet, "{held:?}");
    }
}

#[test]
fn no_helper_is_given_to_a_pane_on_a_machine_out_of_reach() {
    let (local, remote, mut control, mut far) = a_window_over_two_daemons(None);
    helper_in_a_tab(&mut control, "near-helper", "pane-of-one");
    helper_in_a_tab(&mut far, "far-helper", "pane-of-two");
    let (mut near_events, mut far_events) = (local.api(), remote.api());
    near_events.subscribe(&[api::Topic::Panes]);
    far_events.subscribe(&[api::Topic::Panes]);
    let (mut near_log, mut far_log) = (following(&local), following(&remote));
    let link = link_to_workstation(&local, &remote, &mut near_log);
    hear_of_pane(&mut near_events, "far-helper");
    hear_of_pane(&mut far_events, "near-helper");
    crate::linked::cut(link, &mut near_log, &mut far_log, 1);

    let near = adopting(&mut control, "'near-helper'", "far-helper", "");
    let away = adopting(&mut far, "'far-helper'", "near-helper", "");
    assert_eq!([&near[1], &away[1]], ["unreachable", "unreachable"], "{near} {away}");
    assert_eq!(parent_of(&mut control, "near-helper").as_deref(), Some("pane-of-one"));
    assert_eq!(parent_of(&mut far, "far-helper").as_deref(), Some("pane-of-two"));
}

fn signal(pid: u32, name: &str) {
    let mut kill = std::process::Command::new("kill");
    assert!(kill.args([format!("-{name}"), pid.to_string()]).status().unwrap().success());
}

fn screenshot_window(name: &str) -> api::request::Request {
    api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(api::workspace_request::Request::ScreenshotWindow(
            api::workspace_request::ScreenshotWindow { window: name.into() },
        )),
    })
}

#[test]
fn a_window_screenshot_is_asked_of_the_workstations_app_and_only_it_answers() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    let daemon = workstation();
    let mut control = daemon.connect();
    put(&mut control, "window-1", &["t1"]);
    let mut client = daemon.api();
    let code = |asked: ApiAsked| {
        assert_eq!(asked.outcome(), api::Outcome::Refused, "{:?}", asked.answer);
        asked.answer.refusal()
    };
    assert_eq!(code(client.ask(screenshot_window("window-1"))), api::Refusal::NeedsWindow);
    assert_eq!(code(client.ask(screenshot_window("window-9"))), api::Refusal::NotFound);

    let mut app = daemon.connect();
    let subscribe = proto::session_request::Subscribe {
        runs_core_actions: true,
        attends: true,
        ..Default::default()
    };
    expect(&mut app, session(S::Subscribe(subscribe)), proto::Outcome::Done);
    let asking = std::thread::spawn({
        let mut client = daemon.api();
        move || client.ask(screenshot_window("window-1"))
    });
    let asked = app.next_window_screenshot(zeno_harness::PATIENCE).expect("the app is asked");
    assert_eq!(asked.window, "window-1");
    let taken = session(S::WindowScreenshotTaken(proto::WindowScreenshotTaken {
        asked: asked.asked,
        png: PNG.to_vec(),
        width_px: 1600,
        height_px: 1200,
        width_points: 800.0,
        height_points: 600.0,
        refusal: String::new(),
    }));
    let forged = daemon.connect().ask(taken.clone());
    assert_eq!(forged.answer.outcome(), proto::Outcome::Refused, "{:?}", forged.answer);
    expect(&mut app, taken, proto::Outcome::Done);

    let shot = asking.join().unwrap();
    assert_eq!(shot.outcome(), api::Outcome::Done, "{:?}", shot.answer);
    let Some(api::answer::Detail::WindowScreenshot(shot)) = shot.answer.detail else {
        panic!("expected the picture: {:?}", shot.answer);
    };
    assert_eq!((shot.png.as_slice(), shot.width_px, shot.height_points), (PNG, 1600, 600.0));
}

/// With no window asking, the workstation's daemon chooses where a pane given no `rect` floats.
#[test]
fn floats_given_no_place_step_past_the_ones_over_the_same_window() {
    use api::workspace_request::{self as request, change::Request as Verb};

    let daemon = workstation();
    let mut control = daemon.connect();
    make(&mut control, create("local-a", in_new_tab("t1")));
    make(&mut control, create("local-b", beside("local-a", proto::Side::Right)));
    make(&mut control, create("local-c", beside("local-a", proto::Side::Right)));
    let mut held = window("window-1", &["t1"]);
    held.tabs[0].regions[0].pane = Some("local-a".into());
    held.active_tab = Some("t1".into());
    expect(
        &mut control,
        asking(Ask::PutWindow(workspace_request::PutWindow { window: Some(held) })),
        proto::Outcome::Done,
    );
    expect(
        &mut control,
        asking(Ask::FocusWindow(workspace_request::FocusWindow { window_id: "window-1".into() })),
        proto::Outcome::Done,
    );

    let mut client = daemon.api();
    for (at, scope) in ["window", "tab", "window", "tab"].into_iter().enumerate() {
        let made = client.ask(new_pane(api::NewPane {
            operation: format!("new-{at}"),
            floating: Some(true),
            scope: Some(scope.into()),
            ..Default::default()
        }));
        assert_eq!(made.outcome(), api::Outcome::Done, "{:?}", made.answer);
    }
    for (pane, scope) in [("local-b", "tab"), ("local-c", "window")] {
        let floated = workspace_verb(
            &mut client,
            &format!("float-{pane}"),
            Verb::PaneMove(request::PaneMove {
                pane: pane.into(),
                floating: Some(true),
                scope: Some(scope.into()),
                ..Default::default()
            }),
        );
        assert_eq!(floated.outcome(), api::Outcome::Done, "{:?}", floated.answer);
    }

    let over_window: Vec<_> =
        get(&mut control).windows[0].floating.iter().filter_map(|float| float.bounds).collect();
    let tab = snapshot(&mut control).tabs.into_iter().find(|tab| tab.tab == "t1").unwrap();
    let over_tab: Vec<_> =
        tab.floating.unwrap().panes.iter().filter_map(|float| float.bounds).collect();
    assert_eq!((over_window.len(), over_tab.len()), (3, 3));
    let mut origins: Vec<_> = over_window
        .iter()
        .map(|bounds| (bounds.x_fraction, bounds.y_fraction))
        .chain(over_tab.iter().map(|bounds| (bounds.x_fraction, bounds.y_fraction)))
        .collect();
    origins.sort_by(|a, b| a.0.total_cmp(&b.0));
    for pair in origins.windows(2) {
        assert!(
            pair[1].0 - pair[0].0 > 0.02 && pair[1].1 != pair[0].1,
            "two floats share a place: {origins:?}"
        );
    }
}
