//! A pane floating over a workstation's window: the half its own daemon keeps, the half the
//! workstation keeps, and what each does when the other half goes.

use crate::persistence::{record, state_file, stop, until_restored, until_saved};
use crate::reopen::reopened;
use crate::support::*;
use crate::workspace::{asking, carried, eval, get, put, workstation};
use proto::session_request::Request as S;
use proto::window_float_request::{self, Ask, Then};
use proto::workspace_request::{self, Ask as W};
use proto::workspace_snapshot as wire;
use proto::{pane_request, tab_request};
use zeno_core::window_float::{Claim, Entry, Owner, OwnerAsk, Verdict, reconcile};

const WORKSTATION: &str = "d-workstation";

fn float(pane: &str, window: &str, rev: u64) -> proto::request::Service {
    float_for(WORKSTATION, pane, window, rev)
}

fn float_for(workstation: &str, pane: &str, window: &str, rev: u64) -> proto::request::Service {
    session(S::WindowFloat(proto::WindowFloatRequest {
        ask: Some(Ask::Float(window_float_request::Float {
            pane: pane.to_string(),
            workstation_daemon: workstation.to_string(),
            window_id: window.to_string(),
            rev,
        })),
    }))
}

fn release(pane: &str, rev: u64, then: Then) -> proto::request::Service {
    session(S::WindowFloat(proto::WindowFloatRequest {
        ask: Some(Ask::Release(window_float_request::Release {
            pane: pane.to_string(),
            rev,
            then: then.into(),
        })),
    }))
}

fn floats_over(control: &mut Control, pane: &str) -> (Option<String>, u64) {
    let snapshot = snapshot(control);
    let record = record(&snapshot, pane);
    (record.window_float.as_ref().map(|float| float.window_id.clone()), record.window_float_rev)
}

fn tab_of(control: &mut Control, pane: &str) -> proto::Tab {
    let holds = |node: &proto::Node| format!("{node:?}").contains(&format!("\"{pane}\""));
    snapshot(control)
        .tabs
        .into_iter()
        .find(|tab| tab.root.as_ref().is_some_and(holds))
        .unwrap_or_else(|| panic!("no tab holds {pane}"))
}

pub(crate) fn api_pane(daemon: &Daemon, pane: &str) -> api::Pane {
    let mut api = daemon.api();
    let snapshot = api.subscribe(&[api::Topic::Panes]).snapshot().clone();
    snapshot.panes.into_iter().find(|held| held.pane == pane).expect("the API shows the pane")
}

fn a_split() -> (Daemon, Control) {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("work")));
    make(&mut control, create("b", beside("a", proto::Side::Right)));
    (daemon, control)
}

#[test]
fn a_pane_floating_over_a_window_is_alone_in_a_hidden_tab_and_is_not_a_hidden_pane() {
    let (daemon, mut control) = a_split();
    expect(&mut control, float("b", "window-1", 1), proto::Outcome::Done);

    assert_eq!(floats_over(&mut control, "b"), (Some("window-1".to_string()), 1));
    let tab = tab_of(&mut control, "b");
    assert!(tab.hidden && tab.tab != "work", "{tab:?}");
    assert!(!api_pane(&daemon, "b").hidden, "the API showed a floating pane as hidden");
    assert!(!api_pane(&daemon, "a").hidden);

    expect(&mut control, float("b", "window-1", 1), proto::Outcome::AlreadySo);
    let crowding = create_request(create("c", beside("b", proto::Side::Down)));
    expect(&mut control, crowding, proto::Outcome::Refused);
}

/// A window that heard first of the tab losing the pane would take it for closed.
#[test]
fn a_pane_is_said_to_float_before_its_tab_is_said_to_lose_it() {
    let (daemon, mut control) = a_split();
    let mut listener = daemon.connect();
    expect(&mut listener, subscribe_request(), proto::Outcome::Done);
    expect(&mut control, float("b", "window-1", 1), proto::Outcome::Done);

    let floats = |event: &proto::Event| {
        matches!(&event.event, Some(proto::event::Event::PaneChanged(proto::PaneChanged { pane: Some(record) }))
            if record.pane == "b" && record.window_float.is_some())
    };
    let left = |event: &proto::Event| {
        matches!(&event.event, Some(proto::event::Event::TabChanged(proto::TabChanged { tab: Some(tab) }))
            if tab.tab == "work")
    };
    let events =
        events_until(&mut listener, "the tab to lose the pane", |events| events.iter().any(left));
    assert!(events.iter().any(floats), "the tab lost the pane first: {events:?}");
}

#[test]
fn a_request_made_before_the_pane_was_last_placed_is_refused() {
    let (_daemon, mut control) = a_split();
    expect(&mut control, float("b", "window-1", 2), proto::Outcome::Done);
    expect(&mut control, float("b", "window-2", 2), proto::Outcome::Refused);
    expect(&mut control, float("b", "window-2", 1), proto::Outcome::Refused);
    expect(&mut control, release("b", 1, Then::Hide), proto::Outcome::Refused);
    assert_eq!(floats_over(&mut control, "b"), (Some("window-1".to_string()), 2));

    expect(&mut control, float("b", "window-2", 3), proto::Outcome::Done);
    assert_eq!(floats_over(&mut control, "b"), (Some("window-2".to_string()), 3));
    assert_eq!(snapshot(&mut control).tabs.len(), 2, "moving windows made no second hidden tab");
}

#[test]
fn a_released_float_stays_running_as_a_hidden_pane_or_goes_back_to_its_split() {
    let (daemon, mut control) = a_split();
    let original = tab_of(&mut control, "a");
    expect(&mut control, float("b", "window-1", 1), proto::Outcome::Done);

    expect(&mut control, release("b", 1, Then::Hide), proto::Outcome::Done);
    assert_eq!(floats_over(&mut control, "b"), (None, 2));
    assert!(api_pane(&daemon, "b").hidden);
    expect(&mut control, release("b", 2, Then::Hide), proto::Outcome::AlreadySo);
    // The entry it left behind is the older decision now.
    expect(&mut control, float("b", "window-1", 2), proto::Outcome::Refused);

    expect(&mut control, float("b", "window-1", 3), proto::Outcome::Done);
    expect(&mut control, release("b", 3, Then::ShowBack), proto::Outcome::Done);
    assert_eq!(floats_over(&mut control, "b"), (None, 4));
    assert_eq!(tab_of(&mut control, "b").root, original.root);
    assert!(!api_pane(&daemon, "b").hidden);
}

#[test]
fn moving_hiding_or_showing_a_float_on_its_own_daemon_stops_it_floating() {
    let (_daemon, mut control) = a_split();
    expect(&mut control, float("b", "window-1", 1), proto::Outcome::Done);
    let back = pane(pane_request::Request::Move(pane_request::Move {
        pane: "b".to_string(),
        placement: Some(beside("a", proto::Side::Down)),
    }));
    expect(&mut control, back, proto::Outcome::Done);
    assert_eq!(floats_over(&mut control, "b"), (None, 2));
    assert_eq!(tab_of(&mut control, "b").tab, "work");

    expect(&mut control, float("b", "window-1", 3), proto::Outcome::Done);
    let hidden_tab = tab_of(&mut control, "b").tab;
    let show = tab(tab_request::Request::SetHidden(tab_request::SetHidden {
        tab: hidden_tab,
        hidden: false,
        label: None,
    }));
    expect(&mut control, show, proto::Outcome::Done);
    assert_eq!(floats_over(&mut control, "b"), (None, 4));
    assert_eq!(tab_of(&mut control, "b").tab, "work");
}

#[test]
fn a_floated_helper_is_kept_apart_from_its_parents_other_helpers_and_still_saved() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("work")));
    make(&mut control, helper("h1", "a", among_helpers("helpers", "a's helpers")));
    // Alone in the tab made for its parent's helpers, which is not a tab of its own.
    expect(&mut control, float("h1", "window-1", 1), proto::Outcome::Done);
    let floats_in = tab_of(&mut control, "h1");
    assert_ne!(floats_in.tab, "helpers", "the helper floats from its parent's helpers tab");

    make(&mut control, helper("h2", "a", among_helpers("more", "a's helpers")));
    assert_ne!(tab_of(&mut control, "h2").tab, floats_in.tab, "a helper joined the float's tab");
    assert_eq!(floats_over(&mut control, "h1"), (Some("window-1".to_string()), 1));

    until_saved(&daemon, "\"h2\"");
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 3);
    assert_eq!(floats_over(&mut control, "h1"), (Some("window-1".to_string()), 1));
}

#[test]
fn a_float_and_its_rev_survive_a_restart_and_a_handoff() {
    let (mut daemon, mut control) = a_split();
    expect(&mut control, float("b", "window-1", 4), proto::Outcome::Done);
    expect(&mut control, float("a", "window-1", 1), proto::Outcome::Done);
    expect(&mut control, release("a", 1, Then::ShowBack), proto::Outcome::Done);

    until_saved(&daemon, "\"version\": 9");
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 2);
    assert_eq!(floats_over(&mut control, "b"), (Some("window-1".to_string()), 4));
    assert_eq!(floats_over(&mut control, "a"), (None, 2));
    assert!(!api_pane(&daemon, "b").hidden);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let mut control = daemon.connect();
    assert_eq!(floats_over(&mut control, "b"), (Some("window-1".to_string()), 4));
    assert_eq!(floats_over(&mut control, "a"), (None, 2));
    expect(&mut control, float("b", "window-1", 4), proto::Outcome::AlreadySo);
}

#[test]
fn a_closed_float_reopens_where_it_was_before_it_floated() {
    let (_daemon, mut control) = a_split();
    let original = tab_of(&mut control, "a");
    expect(&mut control, float("b", "window-1", 1), proto::Outcome::Done);
    expect(&mut control, close_request("b"), proto::Outcome::Done);
    reopened(&mut control, "b", "reopened");
    assert_eq!(floats_over(&mut control, "b").0, None);
    assert_eq!(tab_of(&mut control, "b").root, original.root);
}

// ---------------------------------------------------------------------------------------------
// The workstation's half, and a daemon that holds both.

fn bounds(x_fraction: f32) -> proto::FloatingBounds {
    proto::FloatingBounds { x_fraction, y_fraction: 0.2, width_fraction: 0.5, height_fraction: 0.5 }
}

fn put_float(machine: &str, pane: &str, window: &str, above_rev: u64) -> proto::request::Service {
    asking(W::PutFloat(workspace_request::PutFloat {
        window_id: window.to_string(),
        daemon: machine.to_string(),
        pane_id: pane.to_string(),
        bounds: Some(bounds(0.1)),
        minimized: false,
        above_rev,
    }))
}

fn set_float(pane: &str, change: workspace_request::set_float::Change) -> proto::request::Service {
    asking(W::SetFloat(workspace_request::SetFloat {
        daemon: "local".to_string(),
        pane_id: pane.to_string(),
        change: Some(change),
    }))
}

fn set_open(window: &str, open: bool) -> proto::request::Service {
    asking(W::SetOpen(workspace_request::SetOpen { window_id: window.to_string(), open }))
}

fn floats(workspace: &proto::WorkspaceSnapshot, window: &str) -> Vec<wire::Float> {
    let window = workspace.windows.iter().find(|held| held.window_id == window);
    window.expect("the window").floating.clone()
}

/// A workstation running panes `a` and `b` in one tab, with one window.
fn a_workstation() -> (Daemon, Control) {
    let daemon = workstation();
    let mut control = daemon.connect();
    make(&mut control, create("a", in_new_tab("work")));
    make(&mut control, create("b", beside("a", proto::Side::Right)));
    put(&mut control, "window-1", &["work"]);
    (daemon, control)
}

#[test]
fn one_request_floats_a_pane_the_workstation_runs_itself() {
    let (daemon, mut control) = a_workstation();
    let placed = carried(&expect(
        &mut control,
        put_float("local", "b", "window-1", 0),
        proto::Outcome::Done,
    ));
    let entry = &floats(&placed, "window-1")[0];
    assert_eq!((entry.pane_id.as_str(), entry.rev, entry.z_order), ("b", 1, 0), "{entry:?}");
    assert!(!placed.daemon_identity.is_empty());

    let snapshot = snapshot(&mut control);
    let float = record(&snapshot, "b").window_float.clone().expect("b floats");
    assert_eq!(
        (float.workstation_daemon, float.window_id.as_str(), float.rev),
        (placed.daemon_identity, "window-1", 1)
    );
    assert!(!api_pane(&daemon, "b").hidden);

    // Putting it again moves it and mints nothing.
    let again = carried(&expect(
        &mut control,
        put_float("local", "b", "window-1", 7),
        proto::Outcome::AlreadySo,
    ));
    assert_eq!(floats(&again, "window-1")[0].rev, 1);
}

#[test]
fn a_float_is_moved_minimized_and_restacked_without_a_new_rev() {
    use workspace_request::set_float::Change;
    let (_daemon, mut control) = a_workstation();
    expect(&mut control, put_float("local", "a", "window-1", 0), proto::Outcome::Done);
    expect(&mut control, put_float("local", "b", "window-1", 0), proto::Outcome::Done);

    expect(&mut control, set_float("a", Change::Bounds(bounds(0.3))), proto::Outcome::Done);
    expect(&mut control, set_float("a", Change::Bounds(bounds(0.3))), proto::Outcome::AlreadySo);
    expect(&mut control, set_float("a", Change::Bounds(bounds(0.9))), proto::Outcome::Refused);
    expect(&mut control, set_float("a", Change::Minimized(true)), proto::Outcome::Done);
    let front = Change::StackPosition(proto::StackPosition::Front.into());
    let raised = carried(&expect(&mut control, set_float("a", front), proto::Outcome::Done));
    let held = floats(&raised, "window-1");
    assert_eq!(
        held.iter().map(|entry| (entry.pane_id.as_str(), entry.z_order)).collect::<Vec<_>>(),
        [("b", 0), ("a", 1)]
    );
    assert_eq!((held[1].bounds, held[1].minimized, held[1].rev), (Some(bounds(0.3)), true, 1));
    expect(&mut control, set_float("nobody", front), proto::Outcome::NotThere);
    assert_eq!(floats_over(&mut control, "a"), (Some("window-1".to_string()), 1));
}

#[test]
fn a_window_that_closes_hides_its_floats_and_keeps_them_running() {
    let (daemon, mut control) = a_workstation();
    expect(&mut control, put_float("local", "b", "window-1", 0), proto::Outcome::Done);
    let closed = carried(&expect(&mut control, set_open("window-1", false), proto::Outcome::Done));
    assert!(floats(&closed, "window-1").is_empty());
    assert_eq!(floats_over(&mut control, "b"), (None, 2));
    assert!(api_pane(&daemon, "b").hidden, "the pane is a hidden pane now, still running");
    expect(&mut control, put_float("local", "b", "window-1", 2), proto::Outcome::Refused);

    expect(&mut control, set_open("window-1", true), proto::Outcome::Done);
    let back = carried(&expect(
        &mut control,
        put_float("local", "b", "window-1", 2),
        proto::Outcome::Done,
    ));
    assert_eq!(floats(&back, "window-1")[0].rev, 3);
    let remove =
        W::RemoveWindow(workspace_request::RemoveWindow { window_id: "window-1".to_string() });
    expect(&mut control, asking(remove), proto::Outcome::Done);
    assert_eq!(floats_over(&mut control, "b"), (None, 4));
}

fn close_workspace_window(daemon: &Daemon, window: &str, guards: Option<api::Guards>) -> ApiAsked {
    use api::workspace_request as workspace;

    daemon.api().ask(api::request::Request::Workspace(api::WorkspaceRequest {
        request: Some(workspace::Request::Change(workspace::Change {
            guards,
            request: Some(workspace::change::Request::WindowClose(workspace::WindowTarget {
                window: window.into(),
            })),
        })),
    }))
}

#[test]
fn a_headless_window_close_hides_its_local_float() {
    let (daemon, mut control) = a_workstation();
    put(&mut control, "window-2", &[]);
    expect(&mut control, put_float("local", "b", "window-1", 0), proto::Outcome::Done);
    assert!(!api_pane(&daemon, "b").hidden);

    let closed = close_workspace_window(&daemon, "window-1", None);
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);

    let workspace = get(&mut control);
    assert!(!workspace.windows.iter().find(|window| window.window_id == "window-1").unwrap().open);
    assert!(floats(&workspace, "window-1").is_empty());
    assert_eq!(floats_over(&mut control, "b"), (None, 2));
    assert!(api_pane(&daemon, "b").hidden, "the live pane is now hidden");
}

#[test]
fn a_refused_move_to_a_stale_tree_keeps_the_window_float() {
    let (daemon, mut control) = a_workstation();
    expect(&mut control, put_float("local", "b", "window-1", 0), proto::Outcome::Done);
    let before = get(&mut control);
    let original = tab_of(&mut control, "a");
    let based_on = original.layout_generation;
    let generation = based_on + 1;
    expect(&mut control, set_tree_request("work", "a", generation, based_on), proto::Outcome::Done);

    let moved = |based_on| {
        pane(pane_request::Request::Move(pane_request::Move {
            pane: "b".into(),
            placement: Some(in_tree("work", "[a|b 0.50]", based_on + 1, based_on)),
        }))
    };
    let refused = expect(&mut control, moved(based_on), proto::Outcome::Refused);
    assert!(refused.answer.reason.contains("layout generation"), "{:?}", refused.answer);
    assert_eq!(floats_over(&mut control, "b"), (Some("window-1".into()), 1));
    assert_eq!(floats(&get(&mut control), "window-1"), floats(&before, "window-1"));
    assert!(!api_pane(&daemon, "b").hidden);

    expect(&mut control, moved(generation), proto::Outcome::Done);
    assert_eq!(tab_of(&mut control, "b").tab, "work");
    assert_eq!(floats_over(&mut control, "b"), (None, 2));
    assert!(floats(&get(&mut control), "window-1").is_empty());

    expect(&mut control, put_float("local", "b", "window-1", 2), proto::Outcome::Done);
    let storage = tab_of(&mut control, "b");
    let moved = pane(pane_request::Request::Move(pane_request::Move {
        pane: "b".into(),
        placement: Some(in_tree(
            &storage.tab,
            "b",
            storage.layout_generation + 1,
            storage.layout_generation,
        )),
    }));
    expect(&mut control, moved, proto::Outcome::Done);
    assert_eq!(floats_over(&mut control, "b"), (None, 4));
    assert_eq!(tab_of(&mut control, "b").tab, storage.tab);
    assert!(api_pane(&daemon, "b").hidden);
}

/// A workstation whose `window-1` shows an idle agent in tab `work`, under a float with the
/// keyboard, `b`, whose agent is working.
fn a_working_float_over_an_idle_tab() -> (Daemon, Control) {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    expect(
        &mut control,
        session(S::SetMachineLinks(proto::SetMachineLinks::default())),
        proto::Outcome::Done,
    );
    make(&mut control, create("pane-of-work", in_new_tab("work")));
    make(&mut control, create("b", beside("pane-of-work", proto::Side::Right)));
    put(&mut control, "window-1", &["work"]);
    put(&mut control, "window-2", &[]);
    daemon.run_agent("pane-of-work");
    daemon.run_agent("b");
    daemon.set_agent_state("b", proto::AgentState::Working);
    expect(&mut control, put_float("local", "b", "window-1", 0), proto::Outcome::Done);
    focus_float(&mut control, "b");
    (daemon, control)
}

/// Brings `window-1` to the front with the keyboard on its float `pane`.
fn focus_float(control: &mut Control, pane: &str) {
    let front = workspace_request::FocusWindow { window_id: "window-1".into() };
    for ask in [W::FocusWindow(front), W::SetFocusedFloat(keyboard_on(pane))] {
        let asked = control.ask(asking(ask));
        assert!(
            matches!(asked.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo),
            "{:?}",
            asked.answer
        );
    }
}

fn keyboard_on(pane: &str) -> workspace_request::SetFocusedFloat {
    workspace_request::SetFocusedFloat { window_id: "window-1".into(), pane_id: Some(pane.into()) }
}

#[test]
fn a_guarded_window_close_checks_the_focused_window_float() {
    let (daemon, mut control) = a_working_float_over_an_idle_tab();

    let before = get(&mut control);
    let idle = api::Guards {
        expect: Some(api::Expect { state: Some("idle".into()), ..Default::default() }),
        ..Default::default()
    };
    let refused = close_workspace_window(&daemon, "window-1", Some(idle));
    assert_eq!(refused.outcome(), api::Outcome::Refused, "{:?}", refused.answer);
    assert_eq!(refused.answer.reason, "guard state");
    assert_eq!(get(&mut control), before);

    let working = api::Guards {
        expect: Some(api::Expect { state: Some("working".into()), ..Default::default() }),
        ..Default::default()
    };
    let closed = close_workspace_window(&daemon, "window-1", Some(working));
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);
}

/// Runs a creation written in Lua while its guard expects `state`, and answers with its ending.
fn created_while(
    control: &mut Control,
    call: &str,
    options: &str,
    state: &str,
) -> (String, String) {
    let operation = format!("{call}-{options}-{state}").replace(['\'', ' ', '=', ','], "-");
    let ended = eval(
        control,
        &format!(
            "local r = zeno.{call}.new{{ operation = '{operation}', await = true, {options}
               expect = {{ state = '{state}' }} }}
             return {{ outcome = r.outcome, reason = r.reason or '', guard = r.guard or '' }}"
        ),
    );
    let word = |field: &str| ended[field].as_str().unwrap_or_default().to_string();
    (word("outcome"), word("guard"))
}

#[test]
fn a_guarded_creation_checks_the_pane_it_starts_from() {
    let (_daemon, mut control) = a_working_float_over_an_idle_tab();
    let creations = [
        ("window", "", "working"),
        ("tab", "", "working"),
        ("tab", "window = 'window-1',", "working"),
        ("tab", "pane = 'pane-of-work',", "idle"),
        ("pane", "floating = true,", "working"),
        ("pane", "window = 'window-1',", "working"),
        ("pane", "tab = 'work',", "idle"),
        ("pane", "tab = 'pane-of-work',", "idle"),
        ("pane", "tab = 'b', floating = true, scope = 'window',", "working"),
        ("pane", "split = 'right',", "idle"),
        ("pane", "tab = 'b', split = 'right',", "idle"),
    ];
    for (call, options, state) in creations {
        let other = if state == "idle" { "working" } else { "idle" };
        let panes = snapshot(&mut control).panes.len();
        let refused = created_while(&mut control, call, options, other);
        assert_eq!(refused, ("refused".into(), "state".into()), "{call}.new {options}");
        assert_eq!(snapshot(&mut control).panes.len(), panes, "{call}.new {options} made a pane");

        let made = created_while(&mut control, call, options, state);
        assert_eq!(made, ("done".into(), String::new()), "{call}.new {options}");
        // A new window or tab can take the keyboard, and the next creation starts from the float.
        focus_float(&mut control, "b");
    }
}

#[test]
fn a_new_tab_starts_where_the_float_with_the_keyboard_is() {
    let daemon = workstation();
    let mut control = daemon.connect();
    let directory = daemon.root().join("of-the-float");
    std::fs::create_dir(&directory).unwrap();
    let directory = directory.canonicalize().unwrap().to_string_lossy().into_owned();
    make(&mut control, create("pane-of-work", in_new_tab("work")));
    make(
        &mut control,
        pane_request::Create {
            directory: Some(directory.clone()),
            ..create("b", beside("pane-of-work", proto::Side::Right))
        },
    );
    put(&mut control, "window-1", &["work"]);
    expect(&mut control, put_float("local", "b", "window-1", 0), proto::Outcome::Done);
    focus_float(&mut control, "b");

    let made = eval(
        &mut control,
        "local r = zeno.tab.new{ operation = 'beside-the-float', await = true }
         return { outcome = r.outcome, reason = r.reason, pane = r.pane }",
    );
    assert_eq!(made["outcome"], "done", "{made}");
    let pane = made["pane"].as_str().expect("the new tab's pane");
    assert_eq!(api_pane(&daemon, pane).directory, directory);
}

#[test]
fn a_float_that_closes_or_is_placed_on_its_daemon_gives_up_its_place() {
    let (_daemon, mut control) = a_workstation();
    expect(&mut control, put_float("local", "a", "window-1", 0), proto::Outcome::Done);
    expect(&mut control, put_float("local", "b", "window-1", 0), proto::Outcome::Done);

    expect(&mut control, close_request("b"), proto::Outcome::Done);
    let held = floats(&get(&mut control), "window-1");
    assert_eq!(held.iter().map(|entry| entry.pane_id.as_str()).collect::<Vec<_>>(), ["a"]);

    expect(&mut control, release("a", 1, Then::ShowBack), proto::Outcome::Done);
    assert!(floats(&get(&mut control), "window-1").is_empty());
}

#[test]
fn a_float_keeps_its_place_through_a_restart_and_a_handoff() {
    let (mut daemon, mut control) = a_workstation();
    let placed = carried(&expect(
        &mut control,
        put_float("local", "b", "window-1", 0),
        proto::Outcome::Done,
    ));
    until_saved(&daemon, "\"version\": 9");
    stop(&mut daemon, &mut control);
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 2);
    assert_eq!(floats(&get(&mut control), "window-1"), floats(&placed, "window-1"));
    assert_eq!(floats_over(&mut control, "b"), (Some("window-1".to_string()), 1));

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let mut control = daemon.connect();
    assert_eq!(floats(&get(&mut control), "window-1"), floats(&placed, "window-1"));
    assert_eq!(floats_over(&mut control, "b"), (Some("window-1".to_string()), 1));
}

#[test]
fn a_workstation_that_lost_its_windows_hides_the_panes_that_floated_over_them() {
    let (mut daemon, mut control) = a_workstation();
    expect(&mut control, put_float("local", "b", "window-1", 0), proto::Outcome::Done);
    until_saved(&daemon, "\"version\": 9");
    stop(&mut daemon, &mut control);
    std::fs::remove_file(daemon.root().join("daemon.workspace.json")).expect("the windows' file");
    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 2);
    until("b to stop floating", || floats_over(&mut control, "b") == (None, 2), ());
    assert!(api_pane(&daemon, "b").hidden);
}

#[test]
fn a_pane_that_does_not_come_back_from_a_restart_loses_its_place() {
    let (mut daemon, mut control) = a_workstation();
    // Only a machine the windows say is at this daemon's own socket is certainly this daemon.
    let shared = W::PutShared(workspace_request::PutShared {
        daemons: vec![wire::Daemon {
            id: "local".to_string(),
            endpoint: Some(wire::daemon::Endpoint::Local(wire::daemon::Local {
                socket_path: Some(daemon.root().join("daemon.sock").display().to_string()),
            })),
        }],
        ..Default::default()
    });
    expect(&mut control, asking(shared), proto::Outcome::Done);
    expect(&mut control, put_float("local", "b", "window-1", 0), proto::Outcome::Done);
    until_saved(&daemon, "\"version\": 9");
    stop(&mut daemon, &mut control);

    let mut saved: serde_json::Value =
        serde_json::from_str(&written(&state_file(&daemon))).unwrap();
    saved["panes"].as_array_mut().unwrap().retain(|pane| pane["pane"] != "b");
    saved["tabs"].as_array_mut().unwrap().retain(|tab| tab["root"]["pane"] != "b");
    saved["version"] = 1.into();
    std::fs::write(state_file(&daemon), serde_json::to_vec(&saved).unwrap()).unwrap();

    daemon.restart();
    let mut control = daemon.connect();
    until_restored(&mut control, 1);
    until("b's place to go", || floats(&get(&mut control), "window-1").is_empty(), ());
}

#[test]
fn the_quick_terminal_floats_over_no_window() {
    let (_daemon, mut control) = a_workstation();
    let ensure = S::EnsureQuickTerminal(proto::session_request::EnsureQuickTerminal::default());
    let quick = match expect(&mut control, session(ensure), proto::Outcome::Done).answer.detail {
        Some(proto::answer::Detail::QuickTerminal(quick)) => quick.pane,
        other => panic!("ensure replied with {other:?}"),
    };
    expect(&mut control, put_float("local", &quick, "window-1", 0), proto::Outcome::Refused);
    expect(&mut control, float(&quick, "window-1", 1), proto::Outcome::Refused);
    assert!(floats(&get(&mut control), "window-1").is_empty());
}

// ---------------------------------------------------------------------------------------------
// A pane on another machine. Nothing joins the two daemons here: the test hears both, as an
// app does, and sends what the rules say.

fn owner_says(control: &mut Control, pane: &str) -> Option<(Option<proto::WindowFloat>, u64)> {
    let snapshot = snapshot(control);
    let record = snapshot.panes.iter().find(|record| record.pane == pane)?;
    Some((record.window_float.clone(), record.window_float_rev))
}

/// What the rules say of `pane`, from both daemons' accounts as they stand.
fn verdict(workstation: &mut Control, owner: Option<&mut Control>, pane: &str) -> Verdict {
    let windows = get(workstation);
    let entry = windows.windows.iter().find_map(|window| {
        let entry = window.floating.iter().find(|entry| entry.pane_id == pane)?;
        Some((window.window_id.clone(), entry.rev, window.open))
    });
    let said = owner.map(|owner| owner_says(owner, pane));
    let owner = match &said {
        None => Owner::Unheard,
        Some(None) => Owner::Gone,
        Some(Some((float, rev))) => Owner::Held {
            floats_over: float.as_ref().map(|float| Claim {
                workstation: &float.workstation_daemon,
                window: &float.window_id,
            }),
            rev: *rev,
        },
    };
    let entry =
        entry.as_ref().map(|(window, rev, open)| Entry { window, rev: *rev, window_open: *open });
    reconcile(&windows.daemon_identity, owner, entry)
}

fn drop_float(machine: &str, pane: &str, rev: u64) -> proto::request::Service {
    asking(W::DropFloat(workspace_request::DropFloat {
        daemon: machine.to_string(),
        pane_id: pane.to_string(),
        rev,
    }))
}

/// A workstation with one window, and a second daemon running pane `x` floating over it.
fn a_float_on_another_machine() -> (Daemon, Control, Daemon, Control, String) {
    let workstation = workstation();
    let mut windows = workstation.connect();
    put(&mut windows, "window-1", &[]);
    let devenv = daemon();
    let mut panes = devenv.connect();
    make(&mut panes, create("x", in_new_tab("remote")));

    let placed = carried(&expect(
        &mut windows,
        put_float("devenv", "x", "window-1", 0),
        proto::Outcome::Done,
    ));
    let identity = placed.daemon_identity.clone();
    // The entry came first, and the rules say how to finish.
    let finish = verdict(&mut windows, Some(&mut panes), "x");
    assert_eq!(
        finish.owner,
        Some(OwnerAsk::Float { window: "window-1".to_string(), rev: 1 }),
        "{finish:?}"
    );
    expect(&mut panes, float_for(&identity, "x", "window-1", 1), proto::Outcome::Done);
    assert_eq!(verdict(&mut windows, Some(&mut panes), "x"), Verdict::default());
    (workstation, windows, devenv, panes, identity)
}

#[test]
fn a_float_on_another_machine_is_left_alone_while_its_daemon_cannot_be_heard() {
    let (_workstation, mut windows, _devenv, _panes, _identity) = a_float_on_another_machine();
    // The workstation runs no pane `x`, and that is no reason to drop the entry.
    put(&mut windows, "window-2", &[]);
    assert_eq!(floats(&get(&mut windows), "window-1").len(), 1);
    assert_eq!(verdict(&mut windows, None, "x"), Verdict::default());
}

#[test]
fn a_pane_closed_on_another_machine_loses_its_place_once_that_machine_is_heard() {
    let (_workstation, mut windows, _devenv, mut panes, _identity) = a_float_on_another_machine();
    expect(&mut panes, close_request("x"), proto::Outcome::Done);
    assert_eq!(floats(&get(&mut windows), "window-1").len(), 1, "nothing told the workstation");

    let heard = verdict(&mut windows, Some(&mut panes), "x");
    assert_eq!(heard, Verdict { owner: None, drop_entry: true });
    expect(&mut windows, drop_float("devenv", "x", 1), proto::Outcome::Done);
    assert!(floats(&get(&mut windows), "window-1").is_empty());
}

#[test]
fn a_window_that_closes_hides_a_float_on_another_machine_once_it_is_told() {
    let (_workstation, mut windows, devenv, mut panes, _identity) = a_float_on_another_machine();
    expect(&mut windows, set_open("window-1", false), proto::Outcome::Done);
    assert_eq!(owner_says(&mut panes, "x").unwrap().1, 1, "nothing told the pane's daemon");

    let heard = verdict(&mut windows, Some(&mut panes), "x");
    assert_eq!(heard.owner, Some(OwnerAsk::Hide { rev: 1 }), "{heard:?}");
    expect(&mut panes, release("x", 1, Then::Hide), proto::Outcome::Done);
    assert_eq!(owner_says(&mut panes, "x"), Some((None, 2)));
    assert!(api_pane(&devenv, "x").hidden);
    assert_eq!(verdict(&mut windows, Some(&mut panes), "x"), Verdict::default());
}

#[test]
fn a_place_dropped_after_the_pane_floated_again_is_refused() {
    let (_workstation, mut windows, _devenv, mut panes, identity) = a_float_on_another_machine();
    // The pane is tiled on its own machine, and floated again before the stale drop arrives.
    expect(&mut panes, release("x", 1, Then::ShowBack), proto::Outcome::Done);
    put(&mut windows, "window-2", &[]);
    let again = carried(&expect(
        &mut windows,
        put_float("devenv", "x", "window-2", 2),
        proto::Outcome::Done,
    ));
    assert_eq!(floats(&again, "window-2")[0].rev, 3);
    expect(&mut windows, drop_float("devenv", "x", 1), proto::Outcome::Refused);
    expect(&mut panes, float_for(&identity, "x", "window-2", 3), proto::Outcome::Done);
    assert_eq!(verdict(&mut windows, Some(&mut panes), "x"), Verdict::default());
}
