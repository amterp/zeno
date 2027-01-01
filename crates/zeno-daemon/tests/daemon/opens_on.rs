//! Which machine a pane opens on when nobody names one (`docs/pane-types.md`, section 11).

use proto::session_request::PushedPlugin;
use serde_json::{Value, json};
use zeno_api as api;
use zeno_harness::new_pane;
use zeno_harness::requests::machine_link;

use crate::api_linked::{LogsOnFailure, identity, made, until_machine};
use crate::lua_types::{make_of_type, with_types};
use crate::machine_links::set;
use crate::pane_types::Listening;
use crate::persistence::{record, until_saved};
use crate::pushed_plugins::{file, pushed};
use crate::support::*;
use crate::work::Machines;
use crate::workspace::put;

const VIEWER: &str = "return { content = 'shell',
    args = { files = { type = 'list', of = 'file', optional = true } } }";
const HOME: &str = "return { content = 'shell', run_on = 'workstation',
    args = { files = { type = 'list', of = 'file', optional = true } } }";

fn holds(daemon: &Daemon, pane: &str) -> bool {
    snapshot(&mut daemon.connect()).panes.iter().any(|held| held.pane == pane)
}

#[test]
fn a_pane_opens_where_its_caller_its_type_or_its_files_say_whichever_daemon_is_asked() {
    let machines = Machines::start();
    let daemons = [&machines.ssh.near, &machines.ssh.far];
    let _logs = LogsOnFailure(&daemons);
    for daemon in daemons {
        let mut control = daemon.connect();
        pushed(&mut control, with_types(&[("viewer", VIEWER), ("home", HOME)]), &Value::Null);
        make_of_type(&mut control, &identity(daemon), "user.home");
    }
    let on = |machine: &str| json!({ "daemon": machine, "path": "/tmp/notes" });
    let (here, there) = (on(&machines.near_machine), on(&machines.far_machine));
    let (near, far) = (0, 1);
    // By which daemon is asked, the near one first: the one that holds the pane.
    let cases = [
        ("nothing", "user.viewer", json!([]), None, [near, far]),
        ("files-there", "user.viewer", json!([there, there]), None, [far, far]),
        ("files-here", "user.viewer", json!([here]), None, [near, near]),
        ("files-on-both", "user.viewer", json!([here, there]), None, [near, far]),
        ("workstation", "user.home", json!([there]), None, [near, near]),
        ("named-there", "user.home", json!([here]), Some(&machines.far_machine), [far, far]),
        ("named-here", "user.viewer", json!([there]), Some(&machines.near_machine), [near, near]),
    ];
    for (name, r#type, files, machine, holders) in cases {
        for (asked, holder) in holders.into_iter().enumerate() {
            let ask = |outcome: api::Outcome| {
                let asked = daemons[asked].api().ask(new_pane(api::NewPane {
                    operation: name.into(),
                    r#type: Some(r#type.into()),
                    args_json: json!({ "files": files }).to_string(),
                    machine: machine.cloned().unwrap_or_default(),
                    ..api::NewPane::default()
                }));
                assert_eq!(asked.outcome(), outcome, "{name}: {:?}", asked.answer);
                made(&asked).pane
            };
            let pane = ask(api::Outcome::Done);
            assert!(holds(daemons[holder], &pane), "{name}, asked of {asked}");
            assert!(!holds(daemons[1 - holder], &pane), "{name}, asked of {asked}");
            let again = ask(api::Outcome::AlreadySo);
            assert_eq!(again, pane, "{name}: asking again makes no other");
        }
    }
    for asked in daemons {
        let helper = asked.api().ask(new_pane(api::NewPane {
            operation: "helper".into(),
            r#type: Some("user.viewer".into()),
            args_json: json!({ "files": [there] }).to_string(),
            helper_of: identity(daemons[near]),
            ..api::NewPane::default()
        }));
        assert!(holds(daemons[near], &made(&helper).pane), "a helper is where its parent is");
    }
}

/// A caller that took "nowhere of its own" for an answer would make the pane in the wrong place,
/// should the type be read a moment later.
#[test]
fn a_daemon_refuses_to_say_where_a_type_opens_that_it_cannot_make_a_pane_of() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let mut ask = |name: &str| {
        let asked = proto::TypeOpensOn { r#type: name.into(), ..Default::default() };
        control.ask(session(proto::session_request::Request::TypeOpensOn(asked))).answer
    };
    assert_eq!(ask("terminal").outcome(), proto::Outcome::Done);
    let unknown = ask("user.none");
    assert_eq!(unknown.outcome(), proto::Outcome::Refused, "{unknown:?}");
    assert!(unknown.reason.contains("user.none"), "{}", unknown.reason);
}

/// Gives `daemon` the type `user.moves`, and waits until it opens on `machine`, or nowhere of its
/// own for an empty one.
fn says(daemon: &Daemon, text: &str, machine: &str) {
    read_as(daemon, with_types(&[("moves", text)]), machine);
}

fn read_as(daemon: &Daemon, plugins: Vec<PushedPlugin>, machine: &str) {
    let mut control = daemon.connect();
    pushed(&mut control, plugins, &Value::Null);
    let asked = proto::TypeOpensOn { r#type: "user.moves".into(), ..Default::default() };
    let asked = session(proto::session_request::Request::TypeOpensOn(asked));
    until(
        "the type to be read",
        || match control.ask(asked.clone()).answer.detail {
            Some(proto::answer::Detail::OpensOn(opens_on)) => opens_on.daemon == machine,
            _ => false,
        },
        (),
    );
}

#[test]
fn a_type_whose_code_is_a_program_opens_where_its_toml_says() {
    let machines = Machines::start();
    let daemon = &machines.ssh.near;
    let least = "contract = '0.1'\ncontent = 'rows'\ncommand = ['moves']\n";
    for (run_on, machine) in
        [("run_on = 'workstation'\n", machines.near_machine.as_str()), ("run_on = 'pane'\n", "")]
    {
        let mut plugins = with_types(&[]);
        plugins[0].files.push(file("panes/moves.toml", &format!("{least}{run_on}")));
        read_as(daemon, plugins, machine);
    }
}

/// A program asks again when it did not hear the answer, and much can have changed by then.
#[test]
fn asking_again_gives_the_same_pane_wherever_its_type_opens_by_then() {
    let machines = Machines::start();
    let (near, far) = (&machines.ssh.near, &machines.ssh.far);
    let _logs = LogsOnFailure(&[near, far]);
    let (at_home, with_files) = ((HOME, machines.near_machine.as_str()), (VIEWER, ""));
    let there = json!([{ "daemon": machines.far_machine, "path": "/tmp/notes" }]);
    for (operation, asked, files, holder, first, then) in [
        ("near-stays", near, &json!([]), near, at_home, with_files),
        ("far-stays", far, &json!([]), far, with_files, at_home),
        ("near-to-far", near, &there, far, with_files, at_home),
        ("far-to-near", far, &json!([]), near, at_home, with_files),
    ] {
        let ask = |outcome: api::Outcome| {
            let asked = asked.api().ask(new_pane(api::NewPane {
                operation: operation.into(),
                r#type: Some("user.moves".into()),
                args_json: json!({ "files": files }).to_string(),
                ..api::NewPane::default()
            }));
            assert_eq!(asked.outcome(), outcome, "{operation}: {:?}", asked.answer);
            made(&asked).pane
        };
        let says = |now: (&str, &str)| [near, far].map(|daemon| says(daemon, now.0, now.1));
        says(first);
        let pane = ask(api::Outcome::Done);
        assert!(holds(holder, &pane), "{operation}");
        says(then);
        assert_eq!(ask(api::Outcome::AlreadySo), pane, "{operation}");
    }
}

fn opening_there(machines: &Machines, operation: &str) -> api::request::Request {
    let there = json!([{ "daemon": machines.far_machine, "path": "/tmp/notes" }]);
    new_pane(api::NewPane {
        operation: operation.into(),
        r#type: Some("user.moves".into()),
        args_json: json!({ "files": there }).to_string(),
        ..api::NewPane::default()
    })
}

/// The daemon asked may be killed while the other machine makes the pane, and only its file can
/// tell the next one where the request went.
#[test]
fn where_an_open_was_sent_is_saved_before_its_answer_comes() {
    let machines = Machines::start_with(&[], &[("ZENO_DAEMON_API_HOLD_STARTED_PANE", "1")]);
    let (near, far) = (&machines.ssh.near, &machines.ssh.far);
    let _logs = LogsOnFailure(&[near, far]);
    for daemon in [near, far] {
        says(daemon, VIEWER, "");
    }
    let hold = far.socket_path().with_extension("api-started.hold");
    std::fs::write(&hold, "").unwrap();
    let mut first = near.api();
    first.send(opening_there(&machines, "slow-open"));
    until(
        "the other machine to start the pane",
        || std::fs::read(&hold).is_ok_and(|mark| mark == b"held"),
        (),
    );
    until_saved(near, "slow-open");
    let meanwhile = near.api().ask(opening_there(&machines, "slow-open"));
    assert_eq!(meanwhile.outcome(), api::Outcome::Unknown, "{:?}", meanwhile.answer);

    std::fs::remove_file(&hold).unwrap();
    until("the pane to be made", || snapshot(&mut far.connect()).panes.len() == 1, ());
    let again = until_some("the first answer", || {
        let again = near.api().ask(opening_there(&machines, "slow-open"));
        (again.outcome() != api::Outcome::Unknown).then_some(again)
    });
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert!(holds(far, &made(&again).pane));
}

/// A daemon that stops before its panes are back keeps the file it read, without what it was
/// asked since.
#[test]
fn a_daemon_bringing_its_panes_back_sends_no_open_to_another_machine() {
    let mut machines = Machines::start();
    says(&machines.ssh.far, VIEWER, "");
    let near = &mut machines.ssh.near;
    make(&mut near.connect(), create("kept", in_new_tab("t1")));
    until_saved(near, "kept");
    near.kill();
    let hold = near.root().join("restore.hold");
    std::fs::write(&hold, "").unwrap();
    near.set_environment("ZENO_DAEMON_RESTORE_HOLD", hold.to_str());
    let mut control = near.restart_restoring();
    set(&mut control, vec![machines.ssh.machine("devenv")], false);
    let near = &machines.ssh.near;
    let _logs = LogsOnFailure(&[near, &machines.ssh.far]);
    until(
        "the far machine to be read",
        || {
            let seen = near.api().subscribe(&[api::Topic::Machines]).snapshot().machines.clone();
            seen.iter().any(|machine| {
                machine.source.as_ref().is_some_and(|at| at.daemon == machines.far_machine)
            })
        },
        (),
    );
    says(near, VIEWER, "");
    let early = near.api().ask(opening_there(&machines, "early"));
    assert_eq!(early.outcome(), api::Outcome::Refused, "{:?}", early.answer);
    assert_eq!(early.answer.refusal(), api::Refusal::Unavailable, "{:?}", early.answer);

    std::fs::remove_file(&hold).unwrap();
    until("the panes to be back", || !snapshot(&mut control).restoring, ());
    let asked = near.api().ask(opening_there(&machines, "early"));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    assert!(holds(&machines.ssh.far, &made(&asked).pane));
}

fn name_of_near_on_its_link(machines: &Machines) -> String {
    let seen =
        machines.ssh.far.api().subscribe(&[api::Topic::Machines]).snapshot().machines.clone();
    let is_near = |machine: &api::Machine| {
        machine.source.as_ref().is_some_and(|source| source.daemon == machines.near_machine)
    };
    seen.into_iter().find(is_near).expect("the far daemon knows the near one").name
}

/// The daemon that keeps the windows places the pane, whichever machine it is on. An SSH machine
/// knows that daemon only by the name its link gave until it has read its identity.
#[test]
fn a_pane_with_a_place_goes_to_the_machine_named_by_identity_or_by_its_link() {
    let machines = Machines::start();
    let (near, far) = (&machines.ssh.near, &machines.ssh.far);
    let _logs = LogsOnFailure(&[near, far]);
    let mut control = near.connect();
    make(&mut control, create("first", in_new_tab("t1")));
    put(&mut control, "window-1", &["t1"]);
    let by_its_link = name_of_near_on_its_link(&machines);
    for (named, holder) in
        [(&machines.far_machine, far), (&machines.near_machine, near), (&by_its_link, near)]
    {
        let asked = near.api().ask(new_pane(api::NewPane {
            operation: named.clone(),
            machine: named.clone(),
            tab: Some("first".into()),
            ..api::NewPane::default()
        }));
        assert_eq!(asked.outcome(), api::Outcome::Done, "{named}: {:?}", asked.answer);
        assert!(holds(holder, &made(&asked).pane), "{named}");
    }
}

#[test]
fn a_linked_machine_with_the_name_of_this_one_gets_the_panes_that_name_it() {
    let machines = Machines::start();
    let (near, far) = (&machines.ssh.near, &machines.ssh.far);
    let _logs = LogsOnFailure(&[near, far]);
    let mut control = near.connect();
    make(&mut control, create("first", in_new_tab("t1")));
    put(&mut control, "window-1", &["t1"]);
    let own_name = name_of_near_on_its_link(&machines);
    let namesake = proto::SshMachine { name: own_name.clone(), ..machines.ssh.machine("devenv") };
    set(&mut control, vec![namesake], false);
    machine_link(&mut control, &own_name);

    let asked = near.api().ask(new_pane(api::NewPane {
        operation: "namesake".into(),
        machine: own_name,
        tab: Some("first".into()),
        ..api::NewPane::default()
    }));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    assert!(holds(far, &made(&asked).pane));
}

/// What became of the first request is written down where it was made.
#[test]
fn a_pane_asked_for_again_is_answered_with_the_link_to_the_windows_daemon_down() {
    let machines = Machines::start();
    let (near, far) = (&machines.ssh.near, &machines.ssh.far);
    let _logs = LogsOnFailure(&[near, far]);
    let mut control = near.connect();
    make(&mut control, create("first", in_new_tab("t1")));
    put(&mut control, "window-1", &["t1"]);
    let ask = |outcome: api::Outcome| {
        let asked = far.api().ask(new_pane(api::NewPane {
            operation: "once".into(),
            tab: Some("first".into()),
            ..api::NewPane::default()
        }));
        assert_eq!(asked.outcome(), outcome, "{:?}", asked.answer);
        made(&asked).pane
    };
    let pane = ask(api::Outcome::Done);
    let mut watching = far.api();
    watching.subscribe(&[api::Topic::Machines]);
    set(&mut control, Vec::new(), false);
    let gone = api::SourceState::Unreachable;
    until_machine(&[near, far], &mut watching, &machines.near_machine, gone);
    assert_eq!(ask(api::Outcome::AlreadySo), pane);
}

#[test]
fn a_pane_that_a_type_opens_goes_to_the_machine_of_its_file() {
    let machines = Machines::start();
    let (near, far) = (&machines.ssh.near, &machines.ssh.far);
    let _logs = LogsOnFailure(&[near, far]);
    let with_key = format!(
        "return {{ content = 'shell', keys = {{ ['cmd+j'] = function(view)
            view:open_pane{{ type = 'user.viewer',
                args = {{ files = {{ {{ daemon = '{}', path = '/tmp/notes' }} }} }} }}
        end }} }}",
        machines.far_machine
    );
    let types = [("viewer", VIEWER), ("opener", with_key.as_str())];
    let (mut control, mut far_control) = (near.connect(), far.connect());
    for control in [&mut control, &mut far_control] {
        pushed(control, with_types(&types), &Value::Null);
        make_of_type(control, "first", "user.viewer");
    }
    let mut pane = Listening::of_type(near, "user.opener", &json!({}));
    put(&mut control, "window-1", &["t1"]);
    pane.take("cmd+j");

    let opened = || {
        let held = snapshot(&mut far_control).panes;
        held.into_iter().find(|held| held.pane != "first").map(|held| held.pane)
    };
    let opened = until_some("the pane to open on the file's machine", opened);
    let there = snapshot(&mut far.connect());
    assert_eq!(record(&there, &opened).r#type.as_ref().unwrap().name, "user.viewer");
    assert!(!holds(near, &opened));
}
