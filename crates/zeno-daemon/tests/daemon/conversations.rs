//! `msg.open` and `msg.close`: a group's conversation shown in the workstation's window, asked for
//! by a plugin there or on a linked machine, or by a program.

use api::workspace_request::{self as request, change::Request as Verb};
use proto::workspace_request::{self, Ask};
use serde_json::{Value, json};

use crate::linked::{join, named};
use crate::support::*;
use crate::workspace::{asking, eval, get, link_to_workstation, put, workspace_verb, workstation};

/// A workstation whose focused window shows a terminal, with the person in group `talk`.
fn with_a_window(daemon: &Daemon) -> Control {
    let mut control = daemon.connect();
    make(&mut control, create("pane-of-one", in_new_tab("one")));
    put(&mut control, "window-1", &["one"]);
    let focus = workspace_request::FocusWindow { window_id: "window-1".into() };
    expect(&mut control, asking(Ask::FocusWindow(focus)), proto::Outcome::Done);
    group(&mut control, "talk", "'@human'");
    control
}

fn group(control: &mut Control, name: &str, members: &str) {
    let made = ended(
        control,
        &format!(
            "zeno.msg.group_new('{name}', {{ operation = 'make-{name}', members = {{ {members} }}, \
             await = true }})"
        ),
    );
    assert_eq!(made["outcome"], "done", "{made}");
}

/// What became of the verb `call` asks for.
fn ended(control: &mut Control, call: &str) -> Value {
    eval(
        control,
        &format!(
            "local r = {call}
             return {{ outcome = r.outcome, reason = r.reason or '', already = r.already or false,
                       pane = r.pane or '', callsign = r.callsign or '', message = r.message or '' }}"
        ),
    )
}

fn open(control: &mut Control, group: &str, opts: &str) -> Value {
    ended(control, &format!("zeno.msg.open('{group}', {{ await = true, {opts} }})"))
}

fn close(control: &mut Control, named: &str) -> Value {
    ended(control, &format!("zeno.msg.close('{named}', {{ await = true }})"))
}

fn pane(ending: &Value) -> String {
    assert_eq!(ending["outcome"], "done", "{ending}");
    ending["pane"].as_str().expect("a pane").to_string()
}

fn how(ending: &Value) -> (&str, &str) {
    (ending["outcome"].as_str().unwrap(), ending["reason"].as_str().unwrap())
}

fn identity(daemon: &Daemon) -> String {
    let client = daemon.api();
    let machine = client.welcome().machine.as_ref().expect("a machine");
    machine.source.as_ref().expect("a source").daemon.clone()
}

fn focused(control: &mut Control) -> Value {
    eval(control, "local pane = zeno.pane.focused() return pane and pane.pane or ''")
}

fn record(control: &mut Control, pane: &str) -> proto::Pane {
    let held = snapshot(control).panes.into_iter().find(|held| held.pane == pane);
    held.unwrap_or_else(|| panic!("no pane {pane}"))
}

fn tab_holding(control: &mut Control, pane: &str) -> proto::Tab {
    let held = snapshot(control).tabs.into_iter().find(|tab| format!("{tab:?}").contains(pane));
    held.unwrap_or_else(|| panic!("no tab holds {pane}"))
}

#[test]
fn a_plugin_opens_finds_and_closes_a_groups_conversation() {
    let daemon = workstation();
    let mut control = with_a_window(&daemon);

    let opened = open(&mut control, "talk", "operation = 'first'");
    let shown = pane(&opened);
    let held = record(&mut control, &shown);
    assert_eq!(held.callsign.as_deref(), opened["callsign"].as_str());
    assert_eq!(held.conversation().expect("a conversation").group, "talk");
    assert_eq!(tab_holding(&mut control, &shown).tab, "one", "beside the focused pane");
    assert_eq!(focused(&mut control), json!(shown));

    let repeated = open(&mut control, "talk", "operation = 'first'");
    assert_eq!((&repeated["pane"], &repeated["already"]), (&json!(shown), &json!(true)));

    ended(&mut control, "zeno.pane.focus('pane-of-one', { await = true })");
    assert_eq!(focused(&mut control), json!("pane-of-one"));
    let hidden = open(&mut control, "talk", "hidden = true");
    assert_eq!((&hidden["pane"], &hidden["already"]), (&json!(shown), &json!(true)));
    assert_eq!(focused(&mut control), json!("pane-of-one"), "hidden leaves the keyboard alone");
    let found = open(&mut control, "talk", "floating = true");
    assert_eq!((&found["pane"], &found["already"]), (&json!(shown), &json!(false)));
    assert_eq!(focused(&mut control), json!(shown), "the pane it has is brought forward");

    assert_eq!(how(&close(&mut control, "talk")), ("done", ""));
    assert!(snapshot(&mut control).panes.iter().all(|held| held.pane != shown));
    assert_eq!(how(&close(&mut control, "talk")), ("refused", "no_pane"));
    let groups = daemon.api().subscribe(&[api::Topic::Messages]).snapshot().groups.clone();
    assert_eq!(groups[0].members, ["@human"], "closing the pane leaves nobody out of the group");
}

#[test]
fn a_hidden_conversation_stays_out_of_every_window_until_it_is_opened() {
    let daemon = workstation();
    let mut control = with_a_window(&daemon);
    let before = get(&mut control);

    let made = pane(&open(&mut control, "talk", "hidden = true"));
    assert!(tab_holding(&mut control, &made).hidden);
    assert_eq!(get(&mut control), before, "no window changed");

    assert_eq!(pane(&open(&mut control, "talk", "")), made);
    let tab = tab_holding(&mut control, &made);
    assert!(!tab.hidden);
    let window = get(&mut control).windows.remove(0);
    assert!(window.tabs.iter().any(|held| held.id == tab.tab), "{window:?}");
    assert_eq!(focused(&mut control), json!(made));

    assert_eq!(how(&close(&mut control, &made)), ("done", ""), "a pane's id names it too");
}

#[test]
fn a_minimized_conversation_in_a_hidden_tab_is_shown_restored_and_focused() {
    let daemon = workstation();
    let mut control = with_a_window(&daemon);
    let made = pane(&open(
        &mut control,
        "talk",
        "tab = 'one', floating = true, scope = 'tab', minimized = true",
    ));
    let hide = ended(&mut control, "zeno.tab.hide('one', { await = true })");
    assert_eq!(how(&hide), ("done", ""), "{hide}");
    assert!(tab_holding(&mut control, &made).hidden);

    let reopened = open(&mut control, "talk", "");
    assert_eq!(how(&reopened), ("done", ""), "{reopened}");
    assert_eq!(pane(&reopened), made);
    let tab = tab_holding(&mut control, &made);
    assert!(!tab.hidden);
    let minimized = eval(&mut control, &format!("return zeno.pane('{made}').floating.minimized"));
    assert_eq!(minimized, json!(false), "minimized conversation should be restored when opened");
    assert_eq!(focused(&mut control), json!(made));
}

#[test]
fn a_pane_hidden_conversation_returns_to_its_original_tab_when_opened() {
    let daemon = workstation();
    let mut control = with_a_window(&daemon);
    let made = pane(&open(&mut control, "talk", "tab = 'one', split = 'right'"));
    let hide = ended(&mut control, &format!("zeno.pane.hide('{made}', {{ await = true }})"));
    assert_eq!(how(&hide), ("done", ""), "{hide}");
    assert!(tab_holding(&mut control, &made).hidden);

    let reopened = open(&mut control, "talk", "");
    assert_eq!(how(&reopened), ("done", ""), "{reopened}");
    assert_eq!(pane(&reopened), made);
    let tab = tab_holding(&mut control, &made);
    assert_eq!(tab.tab, "one");
    assert!(!tab.hidden);
    let window = get(&mut control).windows.remove(0);
    let tabs: Vec<_> = window.tabs.iter().map(|held| held.id.as_str()).collect();
    assert_eq!(tabs, ["one"], "no temporary hidden tab should be added to the window");
    assert_eq!(window.active_tab.as_deref(), Some("one"));
    assert_eq!(focused(&mut control), json!(made));
}

#[test]
fn a_conversation_is_placed_as_a_new_pane_is() {
    let daemon = workstation();
    let mut control = with_a_window(&daemon);
    let floated = pane(&open(
        &mut control,
        "talk",
        "floating = true, scope = 'window', rect = { x = 0.25, y = 0.25, w = 0.5, h = 0.5 }",
    ));
    let window = get(&mut control).windows.remove(0);
    assert_eq!(window.floating.len(), 1);
    assert_eq!(window.floating[0].pane_id, floated);
    assert_eq!(window.focused_float.as_deref(), Some(floated.as_str()));
    assert_eq!(how(&close(&mut control, "talk")), ("done", ""));

    ended(&mut control, "zeno.pane.focus('pane-of-one', { await = true })");
    let minimized = pane(&open(&mut control, "talk", "floating = true, minimized = true"));
    assert_eq!(tab_holding(&mut control, &minimized).tab, "one");
    assert_eq!(focused(&mut control), json!("pane-of-one"), "a minimized pane takes no keys");
    let again = open(&mut control, "talk", "floating = true, minimized = true");
    assert_eq!((&again["pane"], &again["already"]), (&json!(minimized), &json!(true)));
    assert_eq!(focused(&mut control), json!("pane-of-one"), "nor does asking for it again");
}

#[test]
fn a_conversation_opened_in_an_empty_window_gets_a_tab() {
    let daemon = workstation();
    let mut control = daemon.connect();
    put(&mut control, "window-1", &[]);
    let focus = workspace_request::FocusWindow { window_id: "window-1".into() };
    expect(&mut control, asking(Ask::FocusWindow(focus)), proto::Outcome::Done);
    group(&mut control, "talk", "'@human'");

    let shown = pane(&open(&mut control, "talk", ""));
    let tab = tab_holding(&mut control, &shown);
    assert!(!tab.hidden);
    let window = get(&mut control).windows.remove(0);
    assert_eq!(window.tabs.iter().map(|held| &held.id).collect::<Vec<_>>(), [&tab.tab]);
    assert_eq!(focused(&mut control), json!(shown));
}

#[test]
fn a_conversation_that_cannot_be_shown_makes_no_pane() {
    let daemon = workstation();
    let mut control = with_a_window(&daemon);
    join(&mut control, &named("a"), "a", "lobby");
    let panes = snapshot(&mut control).panes.len();

    assert_eq!(how(&open(&mut control, "lobby", "")), ("refused", "not_member"));
    assert_eq!(how(&open(&mut control, "nowhere", "")), ("refused", "no_group"));
    for opts in ["hidden = true, split = 'right'", "split = 'sideways'", "scope = 'tab'"] {
        assert_eq!(how(&open(&mut control, "talk", opts)), ("refused", "invalid"), "{opts}");
    }
    assert_eq!(how(&open(&mut control, "talk", "window = 'window-9'")), ("refused", "no_window"));
    assert_eq!(how(&close(&mut control, "pane-of-one")), ("refused", "no_group"));
    let terminal =
        ended(&mut control, "zeno.msg.close(zeno.pane('pane-of-one'), { await = true })");
    assert_eq!(how(&terminal), ("refused", "no_pane"), "only a conversation's pane is closed");
    assert_eq!(snapshot(&mut control).panes.len(), panes);

    let without_a_window = crate::support::daemon();
    let refused = open(&mut without_a_window.connect(), "talk", "");
    assert_eq!(how(&refused), ("gave_up", "unreachable"));
}

#[test]
fn a_program_opens_and_closes_a_conversation() {
    let daemon = workstation();
    let mut control = with_a_window(&daemon);
    let mut client = daemon.api();
    let opening = || {
        Verb::MsgOpen(request::MsgOpen {
            group: "talk".into(),
            split: Some("down".into()),
            ..Default::default()
        })
    };
    let opened = workspace_verb(&mut client, "open", opening());
    assert_eq!(opened.outcome(), api::Outcome::Done, "{:?}", opened.answer);
    let Some(api::answer::Detail::Made(made)) = opened.answer.detail.clone() else {
        panic!("no pane in {:?}", opened.answer);
    };
    let again = workspace_verb(&mut client, "open", opening());
    assert_eq!(
        (again.outcome(), again.answer.detail),
        (api::Outcome::AlreadySo, opened.answer.detail)
    );

    let closing = |group: Option<&str>, pane: Option<&str>| {
        Verb::MsgClose(request::MsgClose {
            group: group.map(str::to_string),
            pane: pane.map(str::to_string),
        })
    };
    for (operation, named) in
        [("neither", closing(None, None)), ("both", closing(Some("talk"), Some(&made.pane)))]
    {
        let refused = workspace_verb(&mut client, operation, named);
        assert_eq!(refused.answer.refusal(), api::Refusal::Invalid, "{:?}", refused.answer);
    }
    let closed = workspace_verb(&mut client, "close", closing(None, Some(&made.pane)));
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);
    assert!(snapshot(&mut control).panes.iter().all(|held| held.pane != made.pane));
}

/// The group's name is each machine's own, and the window is the workstation's.
#[test]
fn a_plugin_on_a_linked_machine_opens_its_group_in_the_workstations_window() {
    let (local, remote) = (workstation(), daemon());
    let mut control = with_a_window(&local);
    let mut far = remote.connect();
    let mut near_log = following(&local);
    let _link = link_to_workstation(&local, &remote, &mut near_log);
    group(&mut far, "crew", "'@human'");

    let opened = until_some("the workstation to know the group", || {
        let opened = open(&mut far, "crew", "");
        (how(&opened) != ("refused", "no_group")).then_some(opened)
    });
    let shown = pane(&opened);
    let target = record(&mut control, &shown).conversation().expect("a conversation").clone();
    let far_identity = identity(&remote);
    assert_eq!((target.daemon, target.group), (far_identity, "crew".to_string()));
    assert_eq!(pane(&open(&mut control, "crew@far", "")), shown, "one pane under either name");

    assert_eq!(how(&close(&mut far, "crew")), ("done", ""));
    assert!(snapshot(&mut control).panes.iter().all(|held| held.pane != shown));
}

#[test]
fn a_conversation_pane_on_a_linked_machine_is_closed_there() {
    let (local, remote) = (workstation(), daemon());
    let mut control = with_a_window(&local);
    let mut far = remote.connect();
    let mut near_log = following(&local);
    let _link = link_to_workstation(&local, &remote, &mut near_log);
    let daemon = identity(&local);
    for (shown, close_by) in [("far-talk", "talk"), ("far-again", "far-again")] {
        let create = proto::pane_request::CreateConversation {
            pane: shown.into(),
            placement: Some(in_new_tab(&format!("tab-of-{shown}"))),
            conversation: Some(proto::ConversationTarget {
                daemon: daemon.clone(),
                group: "talk".into(),
            }),
            ..Default::default()
        };
        let create = proto::pane_request::Request::CreateConversation(create);
        expect(&mut far, crate::support::pane(create), proto::Outcome::Done);
        until_some("the workstation to know the pane", || {
            (eval(&mut control, &format!("return zeno.pane('{shown}') ~= nil")) == json!(true))
                .then_some(())
        });
        assert_eq!(how(&close(&mut control, close_by)), ("done", ""));
        assert!(snapshot(&mut far).panes.iter().all(|held| held.pane != shown));
    }
}

#[test]
fn a_hidden_conversation_on_a_linked_machine_is_shown_and_focused() {
    let (local, remote) = (workstation(), daemon());
    let mut control = with_a_window(&local);
    let mut far = remote.connect();
    let mut near_log = following(&local);
    let _link = link_to_workstation(&local, &remote, &mut near_log);
    let daemon = identity(&local);
    let hidden_tab = proto::Placement {
        r#where: Some(proto::making::new_tab("tab-hidden-far".to_string(), true)),
    };
    let create = proto::pane_request::CreateConversation {
        pane: "far-hidden".into(),
        placement: Some(hidden_tab),
        conversation: Some(proto::ConversationTarget { daemon, group: "talk".into() }),
        ..Default::default()
    };
    let create = proto::pane_request::Request::CreateConversation(create);
    expect(&mut far, crate::support::pane(create), proto::Outcome::Done);
    until_some("the workstation to know the hidden remote conversation", || {
        (eval(&mut control, "return zeno.pane('far-hidden') ~= nil") == json!(true)).then_some(())
    });
    assert!(tab_holding(&mut far, "far-hidden").hidden);

    let opened = open(&mut control, "talk", "");
    assert_eq!(how(&opened), ("done", ""), "{opened}");
    assert_eq!(pane(&opened), "far-hidden");
    assert!(!tab_holding(&mut far, "far-hidden").hidden);
    let window = get(&mut control).windows.remove(0);
    assert!(window.tabs.iter().any(|held| held.id == "tab-hidden-far"), "{window:?}");
    assert_eq!(focused(&mut control), json!("far-hidden"));
}

#[test]
fn a_workstation_that_predates_conversations_is_sent_nothing() {
    let local = workstation();
    let remote = daemon_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.27")]);
    let mut control = with_a_window(&local);
    let mut near_log = following(&local);
    let _link = link_to_workstation(&local, &remote, &mut near_log);
    let before = snapshot(&mut control).panes.len();
    let refused = open(&mut remote.connect(), "talk", "");
    assert_eq!(how(&refused), ("refused", "peer_too_old"));
    assert_eq!(snapshot(&mut control).panes.len(), before);
}
