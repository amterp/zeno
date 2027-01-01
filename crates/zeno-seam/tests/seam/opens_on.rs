//! `zeno pane new --type` with no machine named: the window asks a daemon where the type opens.

use zeno::proto::{SplitPane, request, response};
use zeno_harness::requests::snapshot;
use zeno_harness::{Daemon, until_some};

use super::ssh_latency::Machines;
use super::surface_input::answer;

const VIEWER: &str = "return { content = 'shell', args = { file = 'file' } }";
const HOME: &str = "return { content = 'shell', run_on = 'workstation' }";

fn split(beside: &str, r#type: &str, file: Option<(&str, &str)>) -> SplitPane {
    let args = file.map(|(daemon, machine)| {
        format!(r#"{{"file":{{"daemon":"{daemon}","machine":"{machine}","path":"/tmp/notes"}}}}"#)
    });
    SplitPane {
        pane_id: beside.into(),
        side: "right".into(),
        r#type: r#type.into(),
        args_json: args.unwrap_or_default(),
        ..SplitPane::default()
    }
}

/// Makes the pane once every daemon has read the type.
fn made(split: &SplitPane) -> String {
    until_some("the pane to be made", || {
        match answer(request::Payload::SplitPane(split.clone())).payload {
            Some(response::Payload::Made(made)) => Some(made.pane_id),
            _ => None,
        }
    })
}

fn holds(daemon: &Daemon, pane: &str) -> bool {
    snapshot(&mut daemon.connect()).panes.iter().any(|held| held.pane == pane)
}

#[test]
fn a_new_pane_goes_to_the_machine_its_type_or_its_file_names() {
    let _turn = zeno::testing::fresh_session();
    let machines = Machines::start("");
    machines.add_type("viewer", VIEWER);
    machines.add_type("home", HOME);
    let far = machines.far().api().welcome().machine.clone().unwrap();
    let there = (far.source.unwrap().daemon, "devenv");

    let home = made(&split("p1devenv00", "user.home", None));
    assert!(holds(machines.laptop(), &home), "the workstation, from a pane on the SSH machine");
    let viewer = made(&split("p1", "user.viewer", Some((&there.0, there.1))));
    assert!(holds(machines.far(), &viewer), "its file's machine, from a pane on this one");
    let named = SplitPane { new_pane_daemon_id: "devenv".into(), ..split("p1", "user.home", None) };
    assert!(holds(machines.far(), &made(&named)), "the machine that was named");

    let gone = split("p1", "user.viewer", Some(("no-such-daemon", "desk")));
    let refused = answer(request::Payload::SplitPane(gone)).payload;
    let Some(response::Payload::Failure(refused)) = refused else { panic!("{refused:?}") };
    assert!(refused.reason.contains("opens on desk"), "{}", refused.reason);
}
