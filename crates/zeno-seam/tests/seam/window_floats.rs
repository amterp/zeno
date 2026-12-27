//! A pane floating over a window: drawn above whichever tab the window shows, changed at once
//! when a person moves it, and kept by two daemons that this window keeps agreeing.
//!
//! Every test holds real windows in one session against real daemons, and reads each daemon's
//! side over a connection of its own.

use zeno::proto::set_window_float::{Change, Tile};
use zeno::proto::{
    BridgeExited, CenteredFloat, ClosePane, CloseWindow, CopyGridInfo, CopyModeStep, CreateTab,
    FloatPlacement, FloatingBounds, FocusPane, OpenWindow, ReadPane, Request, ResizePane, Response,
    RosterChanged, RunAction, SearchOmniBar, SendText, SetFloatingPane, SetTabColor,
    SetWindowFloat, ShowHelpers, SplitPane, TerminalLinkClick, copy_mode_result, copy_mode_step,
    request, response, set_floating_pane, terminal_link_click, view_tree,
};
use zeno::testing::assert_ok;
use zeno_daemon_proto as daemon_proto;
use zeno_daemon_proto::workspace_request::{self as ask, Ask};
use zeno_harness::requests::{create, in_new_tab, make, snapshot};
use zeno_harness::{Control, Daemon, until};

use crate::workspace::{
    answer, bare, change, configured, focus_tab, get, in_window, keyboard_in, last_view, listed,
    one_window, quiet, quiet_session, read_window, rosters, showing_in, start, two_windows,
    until_open_window, until_workspace, window,
};

fn bounds(x_fraction: f32) -> FloatingBounds {
    FloatingBounds { x_fraction, y_fraction: 0.1, width_fraction: 0.4, height_fraction: 0.4 }
}

fn set(window: &str, machine: &str, pane: &str, change: Change) -> Response {
    answer(&in_window(
        window,
        request::Payload::SetWindowFloat(SetWindowFloat {
            pane_id: pane.to_string(),
            daemon_id: machine.to_string(),
            change: Some(change),
        }),
    ))
}

/// The panes a window was last told float over it, from the back, each with its placement.
fn floating(window: &str) -> Vec<(String, FloatPlacement)> {
    let Some(view) = last_view(window) else { return Vec::new() };
    view.window_floating
        .iter()
        .map(|float| {
            let pane = match float.leaf.as_ref().and_then(|leaf| leaf.node.as_ref()) {
                Some(view_tree::Node::Pane(leaf)) => {
                    leaf.pane.as_ref().map(|pane| pane.pane_id.clone()).unwrap_or_default()
                }
                Some(view_tree::Node::Unreachable(leaf)) => leaf.pane_id.clone(),
                _ => String::new(),
            };
            (pane, float.placement.unwrap_or_default())
        })
        .collect()
}

fn floats(window: &str) -> Vec<String> {
    floating(window).into_iter().map(|(pane, _)| pane).collect()
}

/// The panes in the tree of the tab a window shows.
fn tiled(window: &str) -> Vec<String> {
    let view = last_view(window);
    let Some(tree) = view.as_ref().and_then(|view| view.tree.as_ref()) else { return Vec::new() };
    crate::view::leaf_panes(tree).into_iter().map(|(_, pane)| pane.pane_id.clone()).collect()
}

/// Splits the pane a window's keyboard is on, and answers the new pane.
fn a_second_pane(window: &str) -> String {
    let pane = keyboard_in(window).expect("the window's keyboard is on a pane");
    split(window, &pane)
}

/// Splits the only tiled pane of the tab a window shows, and answers the new one.
fn split(window: &str, pane: &str) -> String {
    assert_ok(&answer(&in_window(
        window,
        request::Payload::SplitPane(SplitPane {
            pane_id: pane.to_string(),
            side: "right".to_string(),
            ..SplitPane::default()
        }),
    )));
    until("the split to be drawn", || tiled(window).len() == 2, || format!("{:?}", tiled(window)));
    tiled(window).into_iter().find(|held| held != pane).expect("the new pane")
}

/// Floats a second pane of `window` over it, and answers the pane once it is drawn floating.
fn a_floating_pane(window: &str) -> String {
    let pane = a_second_pane(window);
    assert_ok(&set(window, "", &pane, Change::Float(bounds(0.1))));
    until(
        "the pane to be drawn floating over its window",
        || floats(window) == [pane.clone()] && !tiled(window).contains(&pane),
        || format!("floating {:?}, tiled {:?}", floats(window), tiled(window)),
    );
    pane
}

fn kept(workspace: &daemon_proto::WorkspaceSnapshot, name: &str) -> Vec<String> {
    let held = workspace.windows.iter().find(|window| window.window_id == name);
    held.map(|window| window.floating.iter().map(|float| float.pane_id.clone()).collect())
        .unwrap_or_default()
}

/// The window a pane's own daemon says it floats over.
fn floats_over(control: &mut Control, pane: &str) -> Option<String> {
    let record = snapshot(control).panes.into_iter().find(|held| held.pane == pane)?;
    record.window_float.map(|over| over.window_id)
}

fn runs(control: &mut Control, pane: &str) -> bool {
    snapshot(control).panes.iter().any(|held| held.pane == pane)
}

#[test]
fn resizing_the_focused_window_float_uses_the_configured_distance_and_saves_it() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let config = daemon.zeno_config_with("resize_step = \"20px\"\n");
    one_window(&daemon, &config);
    let window = "window-1";
    let pane = a_floating_pane(window);
    assert_eq!(keyboard_in(window), Some(pane.clone()));
    let before = floating(window)[0].1.bounds.unwrap();

    for direction in ["right", "up"] {
        assert_ok(&answer(&in_window(
            window,
            request::Payload::ResizePane(ResizePane {
                direction: direction.into(),
                cell_width: 5.0,
                cell_height: 10.0,
                region_width: 160.0,
                region_height: 80.0,
                ..Default::default()
            }),
        )));
    }
    let expected = FloatingBounds {
        width_fraction: before.width_fraction + 0.125,
        height_fraction: before.height_fraction - 0.25,
        ..before
    };
    assert_eq!(floating(window)[0].1.bounds, Some(expected));
    assert_eq!(keyboard_in(window), Some(pane.clone()));
    until_workspace(&mut daemon.connect(), "the daemon to save the resized float", |state| {
        state.windows.iter().flat_map(|window| &window.floating).any(|float| {
            float.pane_id == pane
                && float.bounds.is_some_and(|bounds| {
                    bounds.x_fraction.to_bits() == expected.x_fraction.to_bits()
                        && bounds.y_fraction.to_bits() == expected.y_fraction.to_bits()
                        && bounds.width_fraction.to_bits() == expected.width_fraction.to_bits()
                        && bounds.height_fraction.to_bits() == expected.height_fraction.to_bits()
                })
        })
    });
}

#[test]
fn a_pane_floated_over_its_window_stays_drawn_across_a_tab_switch() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let first = one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();

    let pane = a_floating_pane("window-1");

    until_workspace(&mut control, "the daemon to keep the pane's place", |workspace| {
        kept(workspace, "window-1") == [pane.clone()]
    });
    assert_eq!(
        floats_over(&mut control, &pane),
        Some("window-1".to_string()),
        "the pane's own daemon says which window it floats over"
    );
    assert_eq!(keyboard_in("window-1"), Some(pane.clone()), "the keyboard went with the pane");
    let hidden = read_window("window-1").roster.map(|roster| roster.hidden).unwrap_or_default();
    assert!(
        hidden.iter().all(|tab| tab.panes.iter().all(|held| held.pane_id != pane)),
        "a floating pane is not listed among the hidden ones: {hidden:?}"
    );

    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
    )));
    until(
        "the window to show its new tab",
        || showing_in("window-1").is_some_and(|tab| tab != first),
        String::new,
    );
    assert_eq!(floats("window-1"), [pane.as_str()], "the new tab is drawn under the pane");
    assert_ne!(keyboard_in("window-1"), Some(pane.clone()), "the new tab's pane took no keys");

    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::FocusPane(FocusPane { pane_id: pane.clone(), ..FocusPane::default() }),
    )));
    assert_eq!(keyboard_in("window-1"), Some(pane.clone()));
    assert_ne!(showing_in("window-1"), Some(first.clone()), "going to the pane changed the tab");

    focus_tab("window-1", &first);
    assert_eq!(floats("window-1"), [pane.as_str()]);
    assert_ne!(keyboard_in("window-1"), Some(pane.clone()), "the tab gone to took no keys");
    assert!(!tiled("window-1").contains(&pane), "the pane is in no tab's tree");
    assert_eq!(listed("window-1").len(), 2);
}

/// Whether copy mode is on in a pane after one step of it.
fn copying(window: &str, pane: &str, kind: copy_mode_step::Kind) -> bool {
    let grid = CopyGridInfo { cols: 80, rows: 24, total_rows: 24, ..CopyGridInfo::default() };
    let stepped = answer(&in_window(
        window,
        request::Payload::CopyModeStep(CopyModeStep {
            pane_id: pane.to_string(),
            grid: Some(grid),
            kind: Some(kind),
            ..CopyModeStep::default()
        }),
    ));
    let Some(response::Payload::CopyModeResult(result)) = stepped.payload else {
        panic!("a copy-mode step was answered {stepped:?}")
    };
    matches!(result.outcome, Some(copy_mode_result::Outcome::Effect(effect)) if effect.active)
}

#[test]
fn a_pane_floating_over_its_window_stays_in_copy_mode_while_it_is_moved() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let pane = a_floating_pane("window-1");
    let placed = floating("window-1");
    assert!(copying("window-1", &pane, copy_mode_step::Kind::Enter(true)));

    assert_ok(&set("window-1", "", &pane, Change::Float(bounds(0.3))));
    until(
        "the pane to be drawn where it was moved",
        || floating("window-1") != placed,
        String::new,
    );

    let sync = copy_mode_step::Kind::SyncClampToViewport(false);
    assert!(copying("window-1", &pane, sync), "moving the pane ended its copy mode");
}

/// What the daemon keeps of the floats over a window: each pane, and the machine it names.
fn kept_on(workspace: &daemon_proto::WorkspaceSnapshot, name: &str) -> Vec<(String, String)> {
    let floats = &window(workspace, name).floating;
    floats.iter().map(|float| (float.daemon.clone(), float.pane_id.clone())).collect()
}

/// The daemon places a pane under its own name for itself until the windows say what they call
/// it, which a fresh window does only after the daemon has the window.
#[test]
fn a_pane_floated_before_the_windows_name_their_daemon_stays_floating() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let mut control = configured(&daemon);
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    change(&mut control, Ask::PutWindow(ask::PutWindow { window: Some(bare("window-1", true)) }));
    change(
        &mut control,
        Ask::PutFloat(ask::PutFloat {
            window_id: "window-1".to_string(),
            daemon: "local".to_string(),
            pane_id: "p2".to_string(),
            bounds: Some(daemon_bounds(0.1)),
            ..ask::PutFloat::default()
        }),
    );
    assert_eq!(floats_over(&mut control, "p2"), Some("window-1".to_string()));

    one_window(&daemon, &daemon.zeno_config_naming("laptop", &[]));

    until("the pane to be drawn floating", || floats("window-1") == ["p2"], String::new);
    let settled = quiet(&mut control);
    assert_eq!(kept_on(&settled, "window-1"), [("laptop".to_string(), "p2".to_string())]);
    assert_eq!(floats_over(&mut control, "p2"), Some("window-1".to_string()));
    assert_eq!(floats("window-1"), ["p2"]);
}

#[test]
fn a_floating_pane_stays_when_the_config_renames_its_machine() {
    let turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config_naming("laptop", &[]));
    let mut control = daemon.connect();
    let pane = a_floating_pane("window-1");
    let settled = quiet(&mut control);
    assert_eq!(kept_on(&settled, "window-1"), [("laptop".to_string(), pane.clone())]);

    turn.relaunch();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    one_window(&daemon, &daemon.zeno_config_naming("home", &[]));

    until("the pane to be drawn floating", || floats("window-1") == [pane.clone()], String::new);
    let settled = quiet(&mut control);
    assert_eq!(kept_on(&settled, "window-1"), [("home".to_string(), pane.clone())]);
    assert_eq!(floats_over(&mut control, &pane), Some("window-1".to_string()));
}

#[test]
fn a_floating_pane_stays_when_config_reaches_its_daemon_through_a_symlink() {
    use daemon_proto::workspace_snapshot::daemon::Endpoint::Local;

    let turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    let pane = a_floating_pane("window-1");
    assert_eq!(kept_on(&quiet(&mut control), "window-1"), [("local".to_string(), pane.clone())]);

    turn.relaunch();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let alias = daemon.root().join("alias.sock");
    std::os::unix::fs::symlink(daemon.socket_path(), &alias).expect("socket symlink");
    let config = daemon.root().join("alias.toml");
    std::fs::write(&config, format!("[[daemon]]\nid = 'local'\nsocket = '{}'\n", alias.display()))
        .expect("aliased config");
    one_window(&daemon, &config);

    until_workspace(&mut control, "workspace to name the socket symlink", |workspace| {
        workspace.daemons.iter().any(|daemon| {
            matches!(&daemon.endpoint, Some(Local(local))
                if local.socket_path.as_deref() == alias.to_str())
        })
    });
    assert_eq!(floats_over(&mut control, &pane).as_deref(), Some("window-1"));
    until("the pane to be drawn floating", || floats("window-1") == [pane.clone()], String::new);
}

/// Whether `window` takes a click on a custom link in `pane`, and what it opens.
fn click_link(window: &str, pane: &str) -> Result<String, String> {
    let click = TerminalLinkClick {
        daemon_id: "local".to_string(),
        pane_id: pane.to_string(),
        matched: Some(terminal_link_click::Match { text: b"REF-42".to_vec(), captures: vec![] }),
        target: Some(terminal_link_click::Target::UrlTemplate("https://docs.example/$0".into())),
    };
    let request = in_window(window, request::Payload::TerminalLinkClick(click));
    match answer(&request).payload {
        Some(response::Payload::TerminalLinkUrl(opened)) => Ok(opened.url.unwrap_or_default()),
        Some(response::Payload::Failure(failure)) => Err(failure.reason),
        other => panic!("a link click answered {other:?}"),
    }
}

#[test]
fn a_custom_link_opens_from_the_window_its_pane_floats_over_and_no_other() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    two_windows(&daemon, &daemon.zeno_config());
    let opens = Ok("https://docs.example/REF-42".to_string());
    let elsewhere = Err("the clicked terminal is no longer in this window".to_string());
    let pane = a_floating_pane("window-1");
    assert_eq!(click_link("window-1", &pane), opens);
    assert_eq!(click_link("window-2", &pane), elsewhere);

    assert_ok(&set("window-2", "", &pane, Change::Float(bounds(0.1))));
    until(
        "the pane to be drawn floating over the other window",
        || floats("window-2") == [pane.clone()] && floats("window-1").is_empty(),
        || format!("{:?} and {:?}", floats("window-1"), floats("window-2")),
    );
    assert_eq!(click_link("window-2", &pane), opens);
    assert_eq!(click_link("window-1", &pane), elsewhere);

    assert_ok(&set("window-2", "", &pane, Change::Minimized(true)));
    assert_eq!(click_link("window-2", &pane), elsewhere, "a minimized pane is not on screen");

    let tiled = keyboard_in("window-1").expect("the first window's own pane");
    assert_eq!(click_link("window-1", &tiled), opens);
    assert_eq!(click_link("window-2", &tiled), elsewhere);
}

#[test]
fn a_move_and_a_minimize_show_at_once_and_reach_the_daemons_workspace() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    let pane = a_floating_pane("window-1");
    until_workspace(&mut control, "the daemon to keep the pane's place", |workspace| {
        kept(workspace, "window-1") == [pane.clone()]
    });
    let rev = window(&get(&mut control), "window-1").floating[0].rev;

    assert_ok(&set("window-1", "", &pane, Change::Bounds(bounds(0.3))));
    let placed = floating("window-1")[0].1;
    assert_eq!(placed.bounds, Some(bounds(0.3)), "the move waited for the daemon");

    assert_ok(&set("window-1", "", &pane, Change::Minimized(true)));
    assert!(floating("window-1")[0].1.minimized, "the minimize waited for the daemon");
    assert_ne!(keyboard_in("window-1"), Some(pane.clone()), "a minimized pane takes no keys");

    let held = until_workspace(&mut control, "the daemon to hear of both", |workspace| {
        let float = &window(workspace, "window-1").floating[0];
        float.bounds == Some(daemon_bounds(0.3)) && float.minimized
    });
    assert_eq!(window(&held, "window-1").floating[0].rev, rev, "a move is no new decision");

    quiet(&mut control);
    let placed = floating("window-1")[0].1;
    assert!(placed.minimized && placed.bounds == Some(bounds(0.3)), "the daemon undid it");

    let refused = set("window-1", "", &pane, Change::Bounds(bounds(0.9)));
    assert!(refused_it(&refused), "a pane may not be moved out of its window");
}

fn refused_it(response: &Response) -> bool {
    matches!(response.payload, Some(response::Payload::Failure(_)))
}

fn daemon_bounds(x_fraction: f32) -> daemon_proto::FloatingBounds {
    daemon_proto::FloatingBounds {
        x_fraction,
        y_fraction: 0.1,
        width_fraction: 0.4,
        height_fraction: 0.4,
    }
}

#[test]
fn the_tab_floats_requests_reach_a_pane_floating_over_its_window() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let pane = a_floating_pane("window-1");

    let asked = |change| {
        answer(&in_window(
            "window-1",
            request::Payload::SetFloatingPane(SetFloatingPane {
                pane_id: pane.clone(),
                change: Some(change),
                ..SetFloatingPane::default()
            }),
        ))
    };
    assert_ok(&asked(set_floating_pane::Change::Minimized(true)));
    assert!(floating("window-1")[0].1.minimized);
    assert!(refused_it(&asked(set_floating_pane::Change::Float(CenteredFloat {}))));
}

#[test]
fn tiling_a_floating_pane_puts_it_back_in_its_tab_and_drops_its_place() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    let pane = a_floating_pane("window-1");

    assert_ok(&set("window-1", "", &pane, Change::Tile(Tile {})));

    until(
        "the pane to be back in its tab",
        || floats("window-1").is_empty() && tiled("window-1").contains(&pane),
        || format!("floating {:?}, tiled {:?}", floats("window-1"), tiled("window-1")),
    );
    until_workspace(&mut control, "the daemon to drop the pane's place", |workspace| {
        kept(workspace, "window-1").is_empty()
    });
    assert_eq!(floats_over(&mut control, &pane), None);
    assert!(runs(&mut control, &pane));
}

#[test]
fn a_window_that_closes_leaves_its_floating_pane_running_and_hidden() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    two_windows(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    let pane = a_floating_pane("window-2");
    until_workspace(&mut control, "the daemon to keep the pane's place", |workspace| {
        kept(workspace, "window-2") == [pane.clone()]
    });

    assert_ok(&answer(&in_window("window-2", request::Payload::CloseWindow(CloseWindow {}))));

    until(
        "the pane to stop floating over the closed window",
        || runs(&mut control, &pane) && floats_over(&mut control, &pane).is_none(),
        String::new,
    );
    assert!(kept(&get(&mut control), "window-2").is_empty());
    let hidden = read_window("window-1").roster.map(|roster| roster.hidden).unwrap_or_default();
    assert!(
        hidden.iter().any(|tab| tab.panes.iter().any(|held| held.pane_id == pane)),
        "the pane is listed among the hidden ones, to be brought back: {hidden:?}"
    );
}

#[test]
fn reopening_before_the_close_is_sent_still_hides_the_windows_float() {
    use daemon_proto::session_request::Request as SessionRequest;
    use daemon_proto::workspace_snapshot::{self as wire, daemon::Endpoint};
    use zeno::proto::{SetWindowFrame, WindowFrame, WindowRect, event};

    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let (relay, gate) = daemon.holding_requests_where(|request| {
        matches!(
            &request.service,
            Some(daemon_proto::request::Service::Session(daemon_proto::SessionRequest {
                request: Some(SessionRequest::Workspace(asked)),
            })) if match &asked.ask {
                Some(Ask::SetFrame(set)) => set.window_id == "window-1",
                Some(Ask::SetOpen(set)) => set.window_id == "window-2" && set.open,
                _ => false,
            }
        )
    });
    two_windows(&daemon, &relay.zeno_config());
    let mut control = daemon.connect();
    let shared = quiet(&mut control);
    // The relay is the app's transport. The workstation still owns the local panes.
    change(
        &mut control,
        Ask::PutShared(ask::PutShared {
            daemons: vec![wire::Daemon {
                id: "local".into(),
                endpoint: Some(Endpoint::Local(wire::daemon::Local {
                    socket_path: Some(daemon.socket_path().to_string_lossy().into_owned()),
                })),
            }],
            font_sizes: shared.font_sizes,
            removed: shared.removed,
            departed_parts: shared.departed_parts,
        }),
    );
    let pane = a_floating_pane("window-2");
    until_workspace(&mut control, "the daemon to keep the float", |workspace| {
        kept(workspace, "window-2") == [pane.clone()]
    });
    quiet(&mut control);

    let rect = WindowRect { x: 40.0, y: 60.0, width: 900.0, height: 700.0 };
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::SetWindowFrame(SetWindowFrame {
            frame: Some(WindowFrame { rect: Some(rect), full_screen: false }),
            top_left: Some(rect),
            ..SetWindowFrame::default()
        }),
    )));
    until("the relay to hold the frame report", || gate.held() == 1, String::new);
    assert_ok(&answer(&in_window("window-2", request::Payload::CloseWindow(CloseWindow {}))));
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow {
        state_path: daemon.root().join("windows/window-2.toml").to_string_lossy().into_owned(),
        ..OpenWindow::default()
    }))));
    assert_eq!(kept(&get(&mut control), "window-2"), std::slice::from_ref(&pane));
    gate.release_one();
    until("the relay to hold the reopen", || gate.held() == 2, String::new);
    let before_reopen = get(&mut control);
    gate.release_all();

    assert!(!window(&before_reopen, "window-2").open, "the close never reached the daemon");
    until_workspace(&mut control, "the daemon to record the reopen", |workspace| {
        window(workspace, "window-2").open
    });
    let settled = quiet(&mut control);
    assert!(window(&settled, "window-2").open, "the window did not stay open");
    assert!(kept(&settled, "window-2").is_empty(), "the close left its float in the workspace");
    assert!(runs(&mut control, &pane));
    assert_eq!(floats_over(&mut control, &pane), None);
    assert!(floats("window-2").is_empty(), "the reopened window drew the old float");
    assert_eq!(
        crate::workspace::window_events("window-2", |event| matches!(
            event,
            event::Payload::ShutWindow(_)
        )),
        0,
        "the shell was asked to close the reopened window"
    );
}

/// Floats a pane over `window-1` by asking the daemon, as a plugin does.
fn put_float(control: &mut Control, pane: &str) {
    change(
        control,
        Ask::PutFloat(ask::PutFloat {
            window_id: "window-1".to_string(),
            daemon: "local".to_string(),
            pane_id: pane.to_string(),
            bounds: Some(daemon_bounds(0.2)),
            minimized: false,
            above_rev: 0,
        }),
    );
}

#[test]
fn a_place_made_at_the_daemon_is_drawn_here_and_not_erased() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let first = one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    let pane = a_second_pane("window-1");
    until_open_window(&mut control, "window-1", &first);
    quiet(&mut control);

    put_float(&mut control, &pane);

    until(
        "the window to draw the pane floating",
        || floats("window-1") == [pane.clone()],
        || format!("{:?}", floats("window-1")),
    );
    let settled = quiet(&mut control);
    assert_eq!(kept(&settled, "window-1"), [pane.as_str()], "the window erased a place");
    assert_eq!(floating("window-1")[0].1.bounds, Some(bounds_of(0.2)));
}

/// A pane's own daemon says it floats and the workspace says where, in two messages. A shell ends
/// the bridge of a pane a roster leaves out, and a second bridge started a moment later is refused
/// while the first is still attached (kan a_3MIii7HZl).
#[test]
fn a_pane_being_floated_is_in_every_roster_on_the_way() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let first = one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    let pane = a_second_pane("window-1");
    until_open_window(&mut control, "window-1", &first);
    quiet(&mut control);
    let lists = |roster: &RosterChanged| {
        let tiled = roster.tabs.iter().flat_map(|tab| &tab.panes);
        tiled.chain(&roster.window_floating).any(|row| row.pane_id == pane)
    };
    let before = rosters("window-1").len();

    put_float(&mut control, &pane);

    until(
        "the window to draw the pane floating",
        || floats("window-1") == [pane.clone()],
        || format!("{:?}", floats("window-1")),
    );
    let sent = rosters("window-1").split_off(before);
    assert!(!sent.is_empty(), "floating the pane sent no roster");
    let missing = sent.iter().filter(|roster| !lists(roster)).count();
    assert_eq!(missing, 0, "{missing} of {} rosters left the pane out", sent.len());
}

/// It is in no tab, which is how a pane whose tab went to another window is told apart.
#[test]
fn a_floating_pane_whose_bridge_is_lost_gets_another() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let pane = a_floating_pane("window-1");
    let restarts = || {
        let view = last_view("window-1")?;
        let leaf = view.window_floating.first()?.leaf.clone()?;
        crate::view::leaf_panes(&leaf).first().map(|(_, pane)| pane.bridge_restarts)
    };
    assert_eq!(restarts(), Some(0));

    assert_ok(&answer(&Request::new(request::Payload::BridgeExited(BridgeExited {
        daemon_id: "local".to_string(),
        pane_id: pane,
        process_alive: false,
    }))));

    until(
        "the window to ask for another bridge",
        || restarts() == Some(1),
        || format!("the pane is on bridge {:?}", restarts()),
    );
}

#[test]
fn focusing_a_minimized_floating_pane_restores_it_in_front_with_the_keyboard() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let first = a_floating_pane("window-1");
    assert_ok(&set("window-1", "", &first, Change::Minimized(true)));
    let second = a_second_pane("window-1");
    assert_ok(&set("window-1", "", &second, Change::Float(bounds(0.3))));
    until(
        "both panes to be drawn floating",
        || floats("window-1") == [first.clone(), second.clone()],
        || format!("{:?}", floats("window-1")),
    );

    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::FocusPane(FocusPane { pane_id: first.clone(), ..FocusPane::default() }),
    )));

    let drawn = floating("window-1");
    assert_eq!(floats("window-1"), [second, first.clone()], "the focused pane is not in front");
    assert!(!drawn[1].1.minimized, "the focused pane stayed minimized");
    assert_eq!(keyboard_in("window-1"), Some(first));
}

fn bounds_of(x_fraction: f32) -> FloatingBounds {
    FloatingBounds { x_fraction, ..bounds(0.0) }
}

/// Two daemons on this machine in one window, and which of them keeps the windows: the first
/// to say it keeps a workspace, which a test cannot choose.
struct TwoDaemons {
    workstation: Daemon,
    other: Daemon,
    /// What the window calls the daemon that does not keep it, and a pane it runs.
    other_name: &'static str,
    pane: &'static str,
}

fn two_daemons() -> TwoDaemons {
    let laptop = Daemon::start_built();
    let devenv = Daemon::start_built();
    make(&mut laptop.connect(), create("p1laptop00", in_new_tab("t1laptop00")));
    make(&mut devenv.connect(), create("p1devenv00", in_new_tab("t1devenv00")));
    let config = laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]);
    start(&laptop, &config);
    assert_ok(&answer(&Request::new(request::Payload::OpenWindow(OpenWindow::default()))));
    let keeps = |daemon: &Daemon| !get(&mut daemon.connect()).windows.is_empty();
    until("a daemon to keep the window", || keeps(&laptop) || keeps(&devenv), String::new);
    if keeps(&laptop) {
        TwoDaemons { workstation: laptop, other: devenv, other_name: "devenv", pane: "p1devenv00" }
    } else {
        TwoDaemons { workstation: devenv, other: laptop, other_name: "laptop", pane: "p1laptop00" }
    }
}

/// Waits until a daemon's saved state says its pane floats over a window, so that killing the
/// daemon loses nothing a restart needs.
fn until_saved_floating(daemon: &Daemon) -> std::path::PathBuf {
    let state = daemon.root().join("daemon.state.json");
    until(
        "the pane's daemon to save that the pane floats",
        || std::fs::read_to_string(&state).is_ok_and(|saved| saved.contains("\"window_float\"")),
        String::new,
    );
    state
}

#[test]
fn a_pane_on_another_daemon_floats_and_is_kept_while_that_daemon_is_unreachable() {
    let _turn = quiet_session();
    let TwoDaemons { workstation, mut other, other_name, pane } = two_daemons();
    let mut control = workstation.connect();

    assert_ok(&set("window-1", other_name, pane, Change::Float(bounds(0.1))));
    until(
        "the other daemon's pane to be drawn floating",
        || floats("window-1") == [pane.to_string()],
        || format!("{:?}", floats("window-1")),
    );
    assert_eq!(
        floats_over(&mut other.connect(), pane),
        Some("window-1".to_string()),
        "the pane's daemon was told by this window, which hears both"
    );

    until_saved_floating(&other);
    other.kill();
    // Changes that have the two accounts compared again while one of them is a guess.
    let here = if other_name == "devenv" { "laptop" } else { "devenv" };
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab {
            daemon_id: here.to_string(),
            take_focus: true,
            ..CreateTab::default()
        }),
    )));
    assert_ok(&set("window-1", other_name, pane, Change::Bounds(bounds(0.2))));
    let settled = quiet(&mut control);
    assert_eq!(kept(&settled, "window-1"), [pane.to_string()], "the place was dropped");
    assert_eq!(floats("window-1"), [pane.to_string()], "the pane left the window");

    other.restart();
    until("the pane's daemon to be heard again", || runs(&mut other.connect(), pane), String::new);
    let settled = quiet(&mut control);
    assert_eq!(kept(&settled, "window-1"), [pane.to_string()]);
    assert_eq!(
        floats_over(&mut other.connect(), pane),
        Some("window-1".to_string()),
        "a pane that was only unreachable was hidden"
    );
    assert_eq!(floats("window-1"), [pane.to_string()]);
}

#[test]
fn a_pane_gone_while_its_daemon_was_away_loses_its_place_once_the_daemon_is_heard() {
    let _turn = quiet_session();
    let TwoDaemons { workstation, mut other, other_name, pane } = two_daemons();
    let mut control = workstation.connect();
    assert_ok(&set("window-1", other_name, pane, Change::Float(bounds(0.1))));
    until_workspace(&mut control, "the daemon to keep the pane's place", |workspace| {
        kept(workspace, "window-1") == [pane.to_string()]
    });
    until("the pane to be drawn floating", || floats("window-1") == [pane], String::new);

    let state = until_saved_floating(&other);
    other.kill();
    std::fs::remove_file(state).expect("the daemon saved its panes");
    other.restart();

    until_workspace(&mut control, "the place of a pane that is gone to be dropped", |workspace| {
        kept(workspace, "window-1").is_empty()
    });
    assert!(floats("window-1").is_empty());
}

#[test]
fn the_action_floats_the_pane_it_names_and_the_window_lists_it() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let pane = a_second_pane("window-1");

    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::RunAction(RunAction {
            action: "core.float_pane_in_window".to_string(),
            pane: pane.clone(),
            ..RunAction::default()
        }),
    )));

    until(
        "the pane to be drawn floating",
        || floats("window-1") == [pane.clone()],
        || format!("{:?}", floats("window-1")),
    );
    let roster = read_window("window-1").roster.expect("a window has a roster");
    let listed: Vec<&str> = roster.window_floating.iter().map(|row| row.pane_id.as_str()).collect();
    assert_eq!(listed, [pane.as_str()], "the window's list leaves the pane out");
    let row = &roster.window_floating[0];
    assert!(row.on_screen && row.floating.is_some_and(|placed| !placed.minimized), "{row:?}");
    assert!(
        roster.tabs.iter().all(|tab| tab.panes.iter().all(|held| held.pane_id != pane)),
        "the pane is listed in a tab as well"
    );
}

/// Whether a pane's screen holds `text`.
fn shows(pane: &str, text: &str) -> bool {
    let read = answer(&in_window(
        "window-1",
        request::Payload::ReadPane(ReadPane { pane_id: pane.to_string(), ..ReadPane::default() }),
    ));
    format!("{read:?}").contains(text)
}

#[test]
fn what_is_typed_with_the_keyboard_on_a_floating_pane_goes_to_that_pane() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let tile = keyboard_in("window-1").expect("the window's keyboard is on a pane");
    let pane = a_floating_pane("window-1");
    assert_eq!(keyboard_in("window-1"), Some(pane.clone()));

    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::SendText(SendText { text: "echo typed-over-the-window".to_string() }),
    )));

    until(
        "the floating pane to show what was typed",
        || shows(&pane, "typed-over-the-window"),
        String::new,
    );
    assert!(!shows(&tile, "typed-over-the-window"), "the pane behind the float was typed into");
}

#[test]
fn a_request_naming_no_pane_means_the_floating_pane_with_the_keyboard() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    let tile = keyboard_in("window-1").expect("the window's keyboard is on a pane");
    let pane = a_floating_pane("window-1");
    let run = |action: &str| {
        answer(&in_window(
            "window-1",
            request::Payload::RunAction(RunAction {
                action: action.to_string(),
                ..RunAction::default()
            }),
        ))
    };

    assert_ok(&run("core.minimize_floating_pane"));
    assert!(floating("window-1")[0].1.minimized, "the action reached another pane");
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::FocusPane(FocusPane { pane_id: pane.clone(), ..FocusPane::default() }),
    )));

    assert_ok(&answer(&in_window("window-1", request::Payload::ClosePane(ClosePane::default()))));
    until("the floating pane to close", || !runs(&mut control, &pane), String::new);
    assert!(runs(&mut control, &tile), "the pane behind the float was closed");
    until_workspace(&mut control, "the daemon to drop the closed pane's place", |workspace| {
        kept(workspace, "window-1").is_empty()
    });
    assert!(floats("window-1").is_empty());
}

#[test]
fn a_floating_pane_is_closed_by_name_and_gives_the_keyboard_to_a_new_split() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    let tile = keyboard_in("window-1").expect("the window's keyboard is on a pane");
    let pane = a_floating_pane("window-1");

    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::SplitPane(SplitPane {
            pane_id: tile.clone(),
            side: "down".to_string(),
            take_focus: true,
            ..SplitPane::default()
        }),
    )));
    until("the split to be drawn", || tiled("window-1").len() == 2, String::new);
    let made = tiled("window-1").into_iter().find(|held| held != &tile).expect("the new pane");
    assert_eq!(keyboard_in("window-1"), Some(made), "the new pane did not take the keyboard");

    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::ClosePane(ClosePane { pane_id: pane.clone(), ..ClosePane::default() }),
    )));
    until("the floating pane to close", || !runs(&mut control, &pane), String::new);
    assert!(runs(&mut control, &tile));
}

#[test]
fn a_floating_pane_is_found_by_the_omni_bar_and_keeps_its_helpers_under_it() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let mut control = daemon.connect();
    let pane = a_second_pane("window-1");
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::SplitPane(SplitPane {
            pane_id: pane.clone(),
            side: "right".to_string(),
            hidden: true,
            parent: pane.clone(),
            ..SplitPane::default()
        }),
    )));
    quiet(&mut control);
    let helper_under = || {
        let roster = read_window("window-1").roster.expect("a window has a roster");
        let helpers = roster.hidden.iter().chain(&roster.tabs).flat_map(|tab| &tab.panes);
        helpers.filter(|held| held.parent == pane).map(|held| held.under.clone()).next()
    };
    assert_eq!(helper_under(), Some(pane.clone()), "the helper is listed under its parent");

    assert_ok(&set("window-1", "", &pane, Change::Float(bounds(0.1))));
    until("the pane to be drawn floating", || floats("window-1") == [pane.clone()], String::new);
    quiet(&mut control);

    assert_eq!(helper_under(), Some(pane.clone()), "floating the parent lost its helper's row");

    // Shown, its helper is in a tab of the window, and still listed under the floating pane.
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::ShowHelpers(ShowHelpers {
            pane_id: pane.clone(),
            ..ShowHelpers::default()
        }),
    )));
    quiet(&mut control);
    assert_eq!(helper_under(), Some(pane.clone()), "showing a float's helper lost its row");
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::SetTabColor(SetTabColor {
            color: "blue".to_string(),
            ..SetTabColor::default()
        }),
    )));
    quiet(&mut control);
    let colored = |tabs: &[zeno::proto::RosterTab]| {
        tabs.iter().filter(|tab| !tab.color.is_empty()).map(|tab| tab.tab_id.clone()).collect()
    };
    let roster = read_window("window-1").roster.expect("a window has a roster");
    let (on_screen, hidden): (Vec<String>, Vec<String>) =
        (colored(&roster.tabs), colored(&roster.hidden));
    assert!(hidden.is_empty(), "a color for the tab on screen went to a hidden tab: {hidden:?}");
    assert_eq!(on_screen.len(), 1, "{on_screen:?}");
    let found =
        answer(&in_window("window-1", request::Payload::SearchOmniBar(SearchOmniBar::default())));
    assert!(format!("{found:?}").contains(&pane), "the omni bar does not list the floating pane");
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
#[expect(clippy::too_many_lines, reason = "drives full two-daemon scratchpad toggle lifecycle")]
fn scratchpad_docs_example_toggles_from_local_and_remote_panes_across_tabs_and_close() {
    use zeno::proto::{FocusTab, ReadWindow, omni_bar_item, response};
    use zeno_api::{self as api, event::Event as ApiEvent};
    use zeno_daemon_proto::msg_request;

    let _turn = quiet_session();
    zeno::testing::set_typeable_deadline(std::time::Duration::ZERO);
    let laptop = Daemon::start_built();
    let devenv = Daemon::start_built();
    make(&mut laptop.connect(), create("p1", in_new_tab("t1")));
    make(&mut devenv.connect(), create("p9", in_new_tab("t9")));

    let mut events = laptop.api();
    events.subscribe(&[api::Topic::Panes]);
    let mut link = laptop.connect();
    link.send(daemon_proto::request::Service::Msg(daemon_proto::MsgRequest {
        caller: Some(msg_request::Caller { as_name: Some("app".into()), ..Default::default() }),
        request: Some(msg_request::Request::Peer(msg_request::Peer {
            name: "devenv".into(),
            socket: devenv.socket_path().to_string_lossy().into_owned(),
        })),
    }));
    events.event_matching("linked remote pane p9", |event| {
        matches!(&event.event, Some(ApiEvent::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "p9"))
    });

    // Write the exact worked example from docs/cli/plugins.md byte-for-byte as `~/.zeno/init.lua`
    // and bind `user.scratchpad = "cmd+shift+s"` in config.toml.
    let config = laptop.zeno_config_naming("laptop", &[("devenv", &devenv)]);
    let mut toml = std::fs::read_to_string(&config).unwrap();
    toml.push_str("\n[keymap]\nuser.scratchpad = \"cmd+shift+s\"\n");
    std::fs::write(&config, toml).unwrap();
    std::fs::write(laptop.root().join("init.lua"), scratchpad_lua_from_docs()).unwrap();

    one_window(&laptop, &config);

    until(
        "both local and remote panes to appear in window-1",
        || {
            matches!(
                answer(&in_window("window-1", request::Payload::ReadWindow(ReadWindow::default())))
                    .payload,
                Some(response::Payload::Window(window))
                    if window.panes.iter().any(|pane| pane.pane_id == "p1")
                        && window.panes.iter().any(|pane| pane.pane_id == "p9")
            )
        },
        String::new,
    );
    until(
        "user.scratchpad to register on the workstation",
        || {
            let reply = answer(&in_window(
                "window-1",
                request::Payload::SearchOmniBar(SearchOmniBar {
                    query: ">".into(),
                    ..Default::default()
                }),
            ));
            let Some(response::Payload::OmniBarResults(results)) = reply.payload else {
                return false;
            };
            results.items.iter().any(|item| {
                matches!(
                    &item.item,
                    Some(omni_bar_item::Item::PluginAction(action))
                        if action.id == "user.scratchpad"
                )
            })
        },
        String::new,
    );

    let run_toggle = |pane: &str| -> String {
        let reply = answer(&in_window(
            "window-1",
            request::Payload::RunAction(RunAction {
                action: "user.scratchpad".into(),
                pane: pane.into(),
                ..Default::default()
            }),
        ));
        match reply.payload {
            Some(response::Payload::Ok(ok)) => ok.note,
            other => panic!("user.scratchpad failed for pane {pane}: {other:?}"),
        }
    };

    // 1. Focus local tab t1 and toggle from local pane p1: creates quiet window float & focuses it.
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::FocusTab(FocusTab { tab_id: "t1".into(), ..Default::default() }),
    )));
    assert_eq!(run_toggle("p1"), "shown");
    until(
        "scratchpad window float to appear and take keyboard",
        || {
            let list = floating("window-1");
            list.len() == 1
                && !list[0].1.minimized
                && keyboard_in("window-1").as_deref() == Some(list[0].0.as_str())
        },
        || format!("floating {:?}, keyboard {:?}", floating("window-1"), keyboard_in("window-1")),
    );
    let scratch_1 = floats("window-1")[0].clone();
    let placed = floating("window-1")[0].1;
    assert_eq!(
        placed.bounds,
        Some(FloatingBounds {
            x_fraction: 0.15,
            y_fraction: 0.15,
            width_fraction: 0.7,
            height_fraction: 0.65,
        })
    );

    // 2. Switch to remote tab t9 (devenv): scratchpad stays floating over window-1.
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::FocusTab(FocusTab { tab_id: "t9".into(), ..Default::default() }),
    )));
    until("window-1 to show t9", || showing_in("window-1").as_deref() == Some("t9"), String::new);
    assert_eq!(floats("window-1"), [scratch_1.as_str()]);

    // 3. Toggle from remote pane p9: minimizes scratchpad.
    assert_eq!(run_toggle("p9"), "hidden");
    until(
        "scratchpad to minimize",
        || {
            let list = floating("window-1");
            list.len() == 1
                && list[0].0 == scratch_1
                && list[0].1.minimized
                && keyboard_in("window-1").as_deref() != Some(scratch_1.as_str())
        },
        || format!("floating {:?}, keyboard {:?}", floating("window-1"), keyboard_in("window-1")),
    );

    // 4. Toggle again from remote pane p9: restores and focuses scratchpad.
    assert_eq!(run_toggle("p9"), "shown");
    until(
        "scratchpad to restore and take keyboard",
        || {
            let list = floating("window-1");
            list.len() == 1
                && list[0].0 == scratch_1
                && !list[0].1.minimized
                && keyboard_in("window-1").as_deref() == Some(scratch_1.as_str())
        },
        || format!("floating {:?}, keyboard {:?}", floating("window-1"), keyboard_in("window-1")),
    );

    // 5. Close scratchpad and toggle from p9: recreates a fresh scratchpad pane.
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::ClosePane(ClosePane { pane_id: scratch_1.clone(), ..Default::default() }),
    )));
    until(
        "closed scratchpad to disappear from window-1",
        || floats("window-1").is_empty(),
        || format!("floating {:?}", floating("window-1")),
    );

    assert_eq!(run_toggle("p9"), "shown");
    until(
        "recreated scratchpad to appear and take keyboard",
        || {
            let list = floating("window-1");
            list.len() == 1
                && list[0].0 != scratch_1
                && !list[0].1.minimized
                && keyboard_in("window-1").as_deref() == Some(list[0].0.as_str())
        },
        || format!("floating {:?}, keyboard {:?}", floating("window-1"), keyboard_in("window-1")),
    );
}

/// Where each of a window's floating panes starts, over its tab and over the window itself.
fn float_origins(window: &str) -> Vec<(String, (f32, f32))> {
    let view = last_view(window).unwrap_or_default();
    let over_tab = view.floating.iter().filter_map(|float| {
        let leaf = float.leaf.as_ref()?;
        let (_, pane) = crate::view::leaves(leaf).into_iter().next()?;
        Some((pane, float.placement.unwrap_or_default()))
    });
    over_tab
        .chain(floating(window))
        .filter_map(|(pane, placement)| {
            let bounds = placement.bounds?;
            Some((pane, (bounds.x_fraction, bounds.y_fraction)))
        })
        .collect()
}

fn origin(window: &str, pane: &str) -> Option<(f32, f32)> {
    float_origins(window).into_iter().find(|(held, _)| held == pane).map(|(_, origin)| origin)
}

/// Makes a pane floating over the tab a window shows, on the machine named or the tab's own.
fn a_new_float(window: &str, machine: &str) -> String {
    let before = float_origins(window);
    let over = tiled(window).into_iter().next().expect("the tab has a tiled pane");
    assert_ok(&answer(&in_window(
        window,
        request::Payload::SplitPane(SplitPane {
            pane_id: over,
            floating: Some(CenteredFloat {}),
            new_pane_daemon_id: machine.to_string(),
            take_focus: true,
            ..SplitPane::default()
        }),
    )));
    let new = || {
        float_origins(window)
            .into_iter()
            .map(|(pane, _)| pane)
            .find(|pane| before.iter().all(|(held, _)| held != pane))
    };
    until("the new pane to be drawn floating", || new().is_some(), String::new);
    new().expect("just waited for it")
}

fn float_over_window(pane: &str) {
    float_over("window-1", pane);
}

fn float_over(window: &str, pane: &str) {
    assert_ok(&answer(&in_window(
        window,
        request::Payload::RunAction(RunAction {
            action: "core.float_pane_in_window".to_string(),
            pane: pane.to_string(),
            ..RunAction::default()
        }),
    )));
    until(
        "the pane to be drawn floating over the window",
        || floats(window).iter().any(|held| held == pane),
        || format!("{:?}", floats(window)),
    );
}

/// Whether `next` starts a little below and to the right of `last`, so both headers can be grabbed.
fn steps_down_from(last: Option<(f32, f32)>, next: Option<(f32, f32)>) -> bool {
    let (Some(last), Some(next)) = (last, next) else { return false };
    let step = |from: f32, to: f32| (0.02..0.1).contains(&(to - from));
    step(last.0, next.0) && step(last.1, next.1)
}

#[test]
fn each_new_float_opens_a_little_lower_and_to_the_right_of_the_last() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let tile = a_second_pane("window-1");

    let first = a_new_float("window-1", "");
    let second = a_new_float("window-1", "");
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::SetFloatingPane(SetFloatingPane {
            pane_id: tile.clone(),
            change: Some(set_floating_pane::Change::Float(CenteredFloat {})),
            ..SetFloatingPane::default()
        }),
    )));
    until("the tile to float", || origin("window-1", &tile).is_some(), String::new);
    let tiled = tiled("window-1");
    let over_window = split("window-1", &tiled[0]);
    float_over_window(&over_window);

    let at = |pane: &str| origin("window-1", pane);
    let origins = || format!("{:?}", float_origins("window-1"));
    assert!(steps_down_from(at(&first), at(&second)), "{}", origins());
    assert!(steps_down_from(at(&second), at(&tile)), "{}", origins());
    assert!(steps_down_from(at(&tile), at(&over_window)), "{}", origins());
}

#[test]
fn a_dragged_float_keeps_its_place_and_frees_the_one_it_left() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    one_window(&daemon, &daemon.zeno_config());
    let first = a_new_float("window-1", "");
    let opened_at = origin("window-1", &first);
    float_over_window(&first);
    assert_ok(&set("window-1", "", &first, Change::Bounds(bounds(0.5))));
    let dragged = Some((0.5, 0.1));
    until("the drag to be drawn", || origin("window-1", &first) == dragged, String::new);

    let second = a_new_float("window-1", "");
    assert_eq!(origin("window-1", &second), opened_at);

    float_over_window(&first);
    assert_eq!(origin("window-1", &first), dragged, "floating it again moved it");
}

#[test]
fn a_new_float_on_another_machine_steps_past_the_ones_already_there() {
    let _turn = quiet_session();
    let TwoDaemons { workstation: _workstation, other: _other, other_name, pane } = two_daemons();
    until("a tab to be shown", || showing_in("window-1").is_some(), String::new);
    let here = a_new_float("window-1", "");
    let there = a_new_float("window-1", other_name);
    float_over_window(pane);

    let at = |pane: &str| origin("window-1", pane);
    let origins = || format!("{:?}", float_origins("window-1"));
    assert!(steps_down_from(at(&here), at(&there)), "{}", origins());
    assert!(steps_down_from(at(&there), at(pane)), "{}", origins());
}

#[test]
fn a_float_over_a_background_tab_keeps_its_place_when_floated_over_the_window() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    let first = one_window(&daemon, &daemon.zeno_config());
    let pane = a_new_float("window-1", "");
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::SetFloatingPane(SetFloatingPane {
            pane_id: pane.clone(),
            change: Some(set_floating_pane::Change::Bounds(bounds(0.5))),
            ..SetFloatingPane::default()
        }),
    )));
    let dragged = Some((0.5, 0.1));
    until("the drag to be drawn", || origin("window-1", &pane) == dragged, String::new);
    assert_ok(&answer(&in_window(
        "window-1",
        request::Payload::CreateTab(CreateTab { take_focus: true, ..CreateTab::default() }),
    )));
    until(
        "the window to show its new tab",
        || showing_in("window-1").is_some_and(|tab| tab != first),
        String::new,
    );

    float_over_window(&pane);
    assert_eq!(origin("window-1", &pane), dragged);
}

#[test]
fn a_float_over_one_window_keeps_its_place_when_floated_over_another() {
    let _turn = quiet_session();
    let daemon = Daemon::start_built();
    two_windows(&daemon, &daemon.zeno_config());
    let pane = a_floating_pane("window-1");
    assert_ok(&set("window-1", "", &pane, Change::Bounds(bounds(0.5))));

    float_over("window-2", &pane);
    assert_eq!(origin("window-2", &pane), Some((0.5, 0.1)));
    assert!(floats("window-1").is_empty(), "it floats over one window at a time");
}
