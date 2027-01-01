//! Other machines' panes through one daemon's API (MIP-10, section 6; Fencil:
//! public-api-local-socket-and-cluster-relay): a program connected to
//! the near daemon sees the far daemon's panes once the two are linked, drives them through the
//! near one, and is told when the link is down that its requests were not sent, or, when the link
//! went down after sending one, that whether it happened is unknown. Both daemons run here, linked
//! as `linked.rs` links them.

use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use prost::Message;

use crate::linked::{cut, link, link_at};
use crate::lua_types::{make_of_type, with_types};
use crate::pushed_plugins::pushed;
use crate::support::*;
use api::event::Event;
use api::pane_request::Request as Pane;

pub(crate) fn identity(daemon: &Daemon) -> String {
    daemon.api().welcome().machine.as_ref().and_then(|m| m.source.clone()).unwrap().daemon
}

fn send(pane: &str, text: &str) -> api::request::Request {
    on_pane(Pane::Send(api::SendToPane {
        pane: pane.to_string(),
        text: text.to_string(),
        enter: true,
        confirm: true,
        ..api::SendToPane::default()
    }))
}

pub(crate) fn made(asked: &ApiAsked) -> api::MadePane {
    match &asked.answer.detail {
        Some(api::answer::Detail::Made(made)) => made.clone(),
        _ => panic!("the answer names no pane: {:?}", asked.answer),
    }
}

/// A shell pane on `daemon`, made through its own API, once its prompt shows.
fn shell_on(daemon: &Daemon, operation: &str) -> String {
    let asked = daemon.api().ask(new_pane(api::NewPane {
        operation: operation.to_string(),
        ..api::NewPane::default()
    }));
    let pane = made(&asked).pane;
    until_text(&mut daemon.connect(), &pane, "$");
    pane
}

/// The pane an event says something of, if it does.
fn pane_in(event: &api::Event) -> Option<&api::Pane> {
    match &event.event {
        Some(
            Event::PaneAppeared(api::PaneAppeared { pane })
            | Event::PaneChanged(api::PaneChanged { pane }),
        ) => pane.as_deref(),
        _ => None,
    }
}

fn source_state(event: &api::Event, machine: &str) -> Option<api::SourceStatus> {
    match &event.event {
        Some(Event::SourceChanged(api::SourceChanged { status: Some(status) }))
            if status.source.as_ref().is_some_and(|source| source.daemon == machine) =>
        {
            Some(status.clone())
        }
        _ => None,
    }
}

/// Prints the end of each daemon's log if dropped by a panic, as a failed wait's is.
pub(crate) struct LogsOnFailure<'a>(pub(crate) &'a [&'a Daemon]);

impl Drop for LogsOnFailure<'_> {
    fn drop(&mut self) {
        const LINES: usize = 40;
        if !std::thread::panicking() {
            return;
        }
        for daemon in self.0 {
            let path = daemon.root().join("daemon.log");
            let log = std::fs::read_to_string(&path).unwrap_or_else(|error| error.to_string());
            let lines: Vec<&str> = log.lines().collect();
            let last = &lines[lines.len().saturating_sub(LINES)..];
            eprintln!("the end of {}:\n{}", path.display(), last.join("\n"));
        }
    }
}

/// Waits until `client` hears that `machine` reads `state`, printing the logs of `daemons` if it
/// never does. A state `client`'s subscription already held when it was made is never heard.
pub(crate) fn until_machine(
    daemons: &[&Daemon],
    client: &mut Api,
    machine: &str,
    state: api::SourceState,
) -> api::SourceStatus {
    let _logs = LogsOnFailure(daemons);
    let event = client.event_matching(&format!("{machine} to read {state:?}"), |event| {
        source_state(event, machine).is_some_and(|status| status.state() == state)
    });
    source_state(&event, machine).unwrap()
}

#[test]
fn watch_waits_for_local_and_linked_panes_and_wakes_the_calling_pane() {
    let (near, far) = (Daemon::start_detecting(), Daemon::start_detecting());
    let far_machine = identity(&far);
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let owner = "near-watch";
    let watched = "far-watch";
    make(&mut near_control, create(owner, in_new_tab("near")));
    make(&mut far_control, create(watched, in_new_tab("far")));
    near.run_agent(owner);
    far.run_agent(watched);
    near.set_agent_state(owner, proto::AgentState::Working);
    far.set_agent_state(watched, proto::AgentState::Working);
    let far_callsign = snapshot(&mut far_control).panes.remove(0).callsign.unwrap();

    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes, api::Topic::Messages]);
    let _link = link(&near, &far, &mut following(&near), 1);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);

    let command = |client: &mut Api, argv: Vec<String>| {
        let ran = client.ask(api::request::Request::Plugin(api::PluginRequest {
            request: Some(api::plugin_request::Request::RunCommand(api::RunPluginCommand {
                argv,
                caller_pane: Some(owner.to_owned()),
                ..api::RunPluginCommand::default()
            })),
        }));
        let Some(api::answer::Detail::PluginCommandOutcome(outcome)) = ran.answer.detail else {
            panic!("expected a command outcome, got {:?}", ran.answer);
        };
        assert_eq!(outcome.exit, 0, "{outcome:?}");
        outcome
    };
    let remote = format!("{far_callsign}@far");
    let argv = ["watch", "add", "--pane", owner, "--pane", &remote, "--until", "idle"];
    let added = command(&mut client, argv.into_iter().map(str::to_owned).collect());
    let id = added.stdout.split_whitespace().next().unwrap();
    assert!(id.starts_with("w_"), "{added:?}");
    assert!(added.stdout.contains("closes for good"));

    near.set_agent_state(owner, proto::AgentState::Idle);
    let show = |client: &mut Api| {
        let argv = ["watch", "show", id, "--json"].into_iter().map(str::to_owned).collect();
        let outcome = command(client, argv);
        serde_json::from_str::<serde_json::Value>(outcome.json.as_deref().unwrap()).unwrap()
    };
    assert_eq!(show(&mut client)["state"], "armed");

    far.set_agent_state(watched, proto::AgentState::Idle);
    let prefix = format!("watch {id} matched");
    client.event_matching("the watch's message in the caller's inbox", |event| {
        matches!(&event.event, Some(Event::Logged(logged))
            if logged.entry.as_ref().and_then(|entry| entry.what.as_ref()).is_some_and(|what|
                matches!(what, api::entry::What::Post(post) if post.body.starts_with(&prefix)
                    && post.via_plugin.as_deref() == Some("watch"))))
    });
    assert_eq!(show(&mut client)["state"], "done");
}

#[test]
fn watch_stream_waits_for_a_read_before_a_second_wake() {
    for linked in [false, true] {
        let near = Daemon::start_detecting();
        let far = linked.then(Daemon::start_detecting);
        let recipient = far.as_ref().unwrap_or(&near);
        let owner = shell_on(&near, "watch-owner");
        let wake = if linked { shell_on(recipient, "watch-recipient") } else { owner.clone() };
        recipient.run_agent(&wake);
        recipient.set_agent_state(&wake, proto::AgentState::Working);
        let all: Vec<_> = std::iter::once(&near).chain(far.as_ref()).collect();
        let _logs = LogsOnFailure(&all);
        let mut client = near.api();
        client.subscribe(&[api::Topic::Panes, api::Topic::Messages]);
        let _link = far.as_ref().map(|far| {
            let link = link(&near, far, &mut following(&near), 1);
            until_machine(&[&near, far], &mut client, &identity(far), api::SourceState::Current);
            link
        });
        let command = |client: &mut Api, argv: &[&str]| {
            let asked = client.ask(api::request::Request::Plugin(api::PluginRequest {
                request: Some(api::plugin_request::Request::RunCommand(api::RunPluginCommand {
                    argv: argv.iter().map(ToString::to_string).collect(),
                    cwd: near.root().display().to_string(),
                    caller_pane: Some(owner.clone()),
                    ..api::RunPluginCommand::default()
                })),
            }));
            let Some(api::answer::Detail::PluginCommandOutcome(outcome)) = asked.answer.detail
            else {
                panic!("expected a command outcome, got {:?}", asked.answer);
            };
            assert_eq!(outcome.exit, 0, "{outcome:?}");
            outcome
        };
        let script = "echo first; while [ ! -f next ]; do sleep .02; done; echo second; sleep 60";
        let mut inbox = recipient.api();
        inbox.subscribe(&[api::Topic::Messages]);
        let added = command(
            &mut client,
            &["watch", "add", "--cmd", script, "--on-line", "--throttle", "0s", "--wake", &wake],
        );
        let id = added.stdout.split_whitespace().next().unwrap();
        let next_output = |inbox: &mut Api, number| {
            let prefix = format!("watch {id} output #{number} [");
            let event = inbox.event_matching(&prefix, |event| {
                matches!(&event.event, Some(Event::Logged(logged))
                    if logged.entry.as_ref().and_then(|entry| entry.what.as_ref()).is_some_and(|what|
                        matches!(what, api::entry::What::Post(post)
                            if post.body.starts_with(&prefix))))
            });
            let Some(Event::Logged(logged)) = event.event else { unreachable!() };
            logged
        };
        let first = next_output(&mut inbox, 1);
        std::fs::write(near.root().join("next"), []).unwrap();
        let mut near_control = near.connect();
        until_some("Watch to receive both lines", || {
            let status = proto::session_request::Request::PluginStatus(
                proto::session_request::PluginStatus { name: "watch".into() },
            );
            let asked = near_control.ask(session(status));
            match asked.answer.detail {
                Some(proto::answer::Detail::PluginStatus(report)) => {
                    (report.spawn_lines_delivered >= 2).then_some(())
                }
                other => panic!("expected Watch's report, got {other:?}"),
            }
        });
        let shown = command(&mut client, &["watch", "show", id, "--json"]);
        let watch: serde_json::Value =
            serde_json::from_str(shown.json.as_deref().unwrap()).unwrap();
        assert_eq!(watch["stream_sequence"], 1, "linked = {linked}");

        let page = inbox.ask(history(&first.group, 0, 0));
        let posts: Vec<_> = page
            .page()
            .entries
            .iter()
            .filter(|entry| matches!(&entry.what, Some(api::entry::What::Post(_))))
            .map(|entry| entry.number)
            .collect();
        assert_eq!(posts, [first.entry.unwrap().number], "linked = {linked}");

        let caller = proto::msg_request::Caller { pane: Some(wake), ..Default::default() };
        let read = proto::msg_request::Request::Read(proto::msg_request::Read {
            group: Some(first.group),
            ..Default::default()
        });
        expect(&mut recipient.connect(), crate::linked::msg(&caller, read), proto::Outcome::Done);
        let second = next_output(&mut inbox, 2);
        let Some(api::entry::What::Post(post)) = second.entry.unwrap().what else { unreachable!() };
        assert!(post.body.ends_with("\nsecond"), "{post:?}");
        command(&mut client, &["watch", "cancel", id]);
    }
}

/// The card's proof, on one machine: a client of the near daemon sees the far daemon's pane,
/// with the far daemon named as its source, types into it and reads the confirmation and what
/// it printed, makes a pane there, and is answered the same pane when it asks again with the
/// same operation id.
#[test]
fn a_client_of_the_near_daemon_sees_and_drives_the_far_ones_panes() {
    let (near, far) = (daemon(), daemon());
    let far_machine = identity(&far);
    let far_pane = shell_on(&far, "far-1");
    let near_pane = shell_on(&near, "near-0");

    let mut client = near.api();
    let subscribed = client.subscribe(&[api::Topic::Panes, api::Topic::Machines]);
    assert_eq!(subscribed.snapshot().machines.len(), 1, "only the near daemon, before the link");
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);

    let machine = client.event_matching("the far machine", |event| {
        matches!(&event.event, Some(Event::MachineChanged(changed))
            if changed.machine.as_ref().and_then(|m| m.source.as_ref())
                .is_some_and(|source| source.daemon == far_machine))
    });
    let Some(Event::MachineChanged(changed)) = machine.event else { unreachable!() };
    let changed = changed.machine.unwrap();
    assert_eq!(changed.name, "far", "named as the link names it, not by its host name");
    let own = far.api().welcome().machine.clone().unwrap().features;
    assert_eq!(changed.features, own, "the far daemon's own features, as its programs see them");
    let seen = client.event_matching("the far pane", |event| {
        pane_in(event).is_some_and(|pane| pane.pane == far_pane)
    });
    let seen = pane_in(&seen).unwrap();
    assert_eq!(seen.source.as_ref().unwrap().daemon, far_machine, "named by the far daemon");
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);
    until_some("the far daemon's programs to see the near pane, over the same link", || {
        let snapshot = far.api().subscribe(&[api::Topic::Panes]).snapshot().clone();
        snapshot.panes.iter().any(|pane| pane.pane == near_pane).then_some(())
    });

    let typed = client.ask(send(&far_pane, "echo carried-$((6*7))"));
    assert_eq!(typed.outcome(), api::Outcome::Done, "{:?}", typed.answer);
    until_some("the far pane to print what the near daemon sent it", || {
        let read = client.ask(read_pane(&far_pane, None));
        read.pane_text().text.lines().any(|row| row.trim_end() == "carried-42").then_some(())
    });
    let recorded = crate::api_panes::current_pane(&far, &far_pane)
        .last_input_at_ms
        .expect("the far daemon saw the input");
    expect(
        &mut far.connect(),
        pane(proto::pane_request::Request::Quiet(proto::pane_request::Quiet {
            pane: far_pane.clone(),
            quiet: true,
        })),
        proto::Outcome::Done,
    );
    let quiet = client.event_matching("the far pane to become quiet", |event| {
        pane_in(event).is_some_and(|pane| pane.pane == far_pane && pane.quiet)
    });
    assert_eq!(pane_in(&quiet).unwrap().last_input_at_ms, Some(recorded));

    let new_there = || {
        new_pane(api::NewPane {
            operation: "near-1".to_string(),
            machine: far_machine.clone(),
            name: "made-from-near".to_string(),
            ..api::NewPane::default()
        })
    };
    let asked = client.ask(new_there());
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let there = made(&asked);
    let heard = asked
        .events
        .iter()
        .find(|event| pane_in(event).is_some_and(|pane| pane.pane == there.pane));
    let heard = heard.expect("the new pane reached the near view before the answer");
    assert_eq!(heard.correlation, asked.answer.correlation, "and as this request's own");
    let far_snapshot = far.api().subscribe(&[api::Topic::Panes]).snapshot().clone();
    assert!(far_snapshot.panes.iter().any(|pane| pane.pane == there.pane), "made on far");

    let again = client.ask(new_there());
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(made(&again).pane, there.pane, "the first answer's pane, made once");

    let closed = client.ask(on_pane(Pane::Close(api::ClosePane {
        pane: there.pane.clone(),
        ..api::ClosePane::default()
    })));
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);
    assert!(
        closed.events.iter().any(|event| {
            matches!(&event.event, Some(Event::PaneClosed(gone)) if gone.pane == there.pane)
        }),
        "the close reached the near view before the answer: {:?}",
        closed.events
    );
    reopen_and_make_a_helper_there(&mut client, &far, &far_pane, &there.pane);
}

/// A program subscribed to machines alone, before a link comes up, hears the new machine and its
/// name before anything else about it: without that event the far daemon's panes, which name it
/// only by its identity, would have no machine name until the next snapshot.
#[test]
fn a_machine_linked_after_a_subscription_to_machines_is_announced_with_its_name() {
    let (near, far) = (daemon(), daemon());
    let far_machine = identity(&far);
    let mut client = near.api();
    let subscribed = client.subscribe(&[api::Topic::Machines]);
    assert_eq!(subscribed.snapshot().machines.len(), 1, "only the near daemon, before the link");
    let mut near_log = following(&near);
    let _logs = LogsOnFailure(&[&near, &far]);
    let _holding = link(&near, &far, &mut near_log, 1);

    let Some(Event::MachineChanged(changed)) = client.next_event().event else {
        panic!("the first event about the linked machine announces it");
    };
    let machine = changed.machine.unwrap();
    assert_eq!(machine.source.unwrap().daemon, far_machine);
    assert_eq!(machine.name, "far");
}

/// Another machine's daemon reads this one's panes over a channel of the link, and a channel is
/// never a way to post as this machine's participants: the link for messages checks every name
/// it carries, and a channel does not.
#[test]
fn a_channel_from_another_daemon_is_served_panes_and_refused_messages() {
    use proto::peer_frame::Frame;

    let far = daemon();
    let (mut link, _) = proto::connection::connect(
        far.socket_path(),
        proto::ConnectionKind::Peer,
        "a test posing as another daemon",
    )
    .unwrap();
    let introduce = proto::Introduce {
        name: "near".to_string(),
        you: "far".to_string(),
        human_here: Some(true),
        home_claim_id: None,
        home_attended: false,
        overlay_features: Vec::new(),
    };
    proto::connection::send(
        &mut link,
        &proto::PeerFrame { frame: Some(Frame::Introduce(introduce)) },
    )
    .unwrap();
    let mut on_channel = |frame: Vec<u8>| -> Vec<u8> {
        let carried =
            proto::ApiFrame { channel: 1, yours: false, frame, end: false, carried: None };
        proto::connection::send(&mut link, &proto::PeerFrame { frame: Some(Frame::Api(carried)) })
            .unwrap();
        loop {
            let frame = proto::connection::receive::<proto::PeerFrame>(&mut link).unwrap().unwrap();
            if let Some(Frame::Api(carried)) = frame.frame
                && carried.yours
                && carried.channel == 1
            {
                return carried.frame;
            }
        }
    };
    let hello = zeno_api::connection::hello(test_client());
    let welcomed = api::HelloAnswer::decode(on_channel(hello.encode_to_vec()).as_slice()).unwrap();
    let Some(api::hello_answer::Answer::Welcome(welcome)) = welcomed.answer else {
        panic!("{welcomed:?}")
    };
    let features = welcome.machine.unwrap().features.unwrap();
    let own = far.api().welcome().machine.clone().unwrap().features.unwrap();
    assert_eq!(features, own, "what the daemon serves its programs, for the other to show them");
    let welcomed_as = features;
    let mut ask = |request: api::request::Request| -> api::Answer {
        let request = api::Request { correlation: "c".to_string(), request: Some(request) };
        let answered = on_channel(request.encode_to_vec());
        match api::DaemonMessage::decode(answered.as_slice()).unwrap().message {
            Some(api::daemon_message::Message::Answer(answer)) => answer,
            other => panic!("expected an answer, got {other:?}"),
        }
    };
    let posted = ask(post(api::NewPost {
        operation: "p".to_string(),
        body: "as somebody here".to_string(),
        r#as: "builder".to_string(),
        ..api::NewPost::default()
    }));
    assert_eq!(
        (posted.outcome(), posted.refusal()),
        (api::Outcome::Refused, api::Refusal::Unsupported),
        "{posted:?}"
    );
    let attention = ask(subscribe_to(&[api::Topic::Attention]));
    assert_eq!(
        (attention.outcome(), attention.refusal()),
        (api::Outcome::Refused, api::Refusal::Unsupported),
        "what the human is doing here is not another daemon's to read: {attention:?}"
    );
    let made =
        ask(new_pane(api::NewPane { operation: "n".to_string(), ..api::NewPane::default() }));
    assert_eq!(made.outcome(), api::Outcome::Done, "{made:?}");
    let machines = ask(subscribe_to(&[api::Topic::Machines]));
    let Some(api::answer::Detail::Snapshot(snapshot)) = machines.detail else {
        panic!("{machines:?}")
    };
    let told: Vec<_> = snapshot.machines.into_iter().map(|machine| machine.features).collect();
    assert_eq!(told, [Some(welcomed_as)], "the machines topic says what the Welcome said");
}

/// Through `client` of the near daemon: reopens `closed`, a pane closed on `far`, and asks the
/// same again with and without naming the machine; then makes a helper of `parent`, a pane there.
fn reopen_and_make_a_helper_there(client: &mut Api, far: &Daemon, parent: &str, closed: &str) {
    let far_machine = identity(far);
    let reopened = client.ask(on_pane(Pane::Reopen(api::ReopenPane {
        operation: "near-reopen".to_string(),
        pane: closed.to_string(),
        ..api::ReopenPane::default()
    })));
    assert_eq!(reopened.outcome(), api::Outcome::Done, "{:?}", reopened.answer);
    assert_eq!(made(&reopened).pane, closed, "the same pane, back on the far daemon");
    let reopened_again = client.ask(on_pane(Pane::Reopen(api::ReopenPane {
        operation: "near-reopen".to_string(),
        pane: closed.to_string(),
        ..api::ReopenPane::default()
    })));
    assert_eq!(
        reopened_again.outcome(),
        api::Outcome::AlreadySo,
        "a repeat goes to the far daemon, which remembers the operation: {:?}",
        reopened_again.answer
    );
    let named = client.ask(on_pane(Pane::Reopen(api::ReopenPane {
        operation: "near-reopen".to_string(),
        pane: closed.to_string(),
        machine: far_machine.clone(),
    })));
    assert_eq!(
        named.outcome(),
        api::Outcome::AlreadySo,
        "naming the machine reaches the same operation, from any near daemon: {:?}",
        named.answer
    );

    let helper = client.ask(new_pane(api::NewPane {
        operation: "near-helper".to_string(),
        helper_of: parent.to_string(),
        ..api::NewPane::default()
    }));
    assert_eq!(helper.outcome(), api::Outcome::Done, "{:?}", helper.answer);
    let helper = made(&helper).pane;
    let far_snapshot = far.api().subscribe(&[api::Topic::Panes]).snapshot().clone();
    let made_there = far_snapshot.panes.iter().find(|pane| pane.pane == helper);
    assert_eq!(
        made_there.and_then(|pane| pane.parent.as_deref()),
        Some(parent),
        "on its parent's machine"
    );
}

/// A link that goes down leaves the far panes in the snapshot, unreachable with what they were
/// last doing; a request about one is not sent; and the link coming back brings them back.
#[test]
fn a_cut_link_leaves_the_far_panes_unreachable_and_requests_about_them_not_sent() {
    let (near, far) = (daemon(), daemon());
    let far_machine = identity(&far);
    let far_pane = shell_on(&far, "far-1");
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);
    let before = near.api().subscribe(&[api::Topic::Panes]).snapshot().clone();
    let before = before.panes.iter().find(|pane| pane.pane == far_pane).unwrap().state();

    cut(holding, &mut near_log, &mut far_log, 1);
    let unreachable = client.event_matching("the far pane unreachable", |event| {
        pane_in(event).is_some_and(|pane| {
            pane.pane == far_pane && pane.state() == api::PaneState::Unreachable
        })
    });
    let lost = pane_in(&unreachable).unwrap();
    assert_eq!(lost.last_state(), before, "with its last state");
    assert_eq!(lost.state_source(), api::StateSource::Link);
    assert_eq!(lost.in_reach, Some(false));
    assert!(lost.rest.is_none() && lost.block.is_none() && lost.wait.is_none());
    assert!(lost.unread_input.is_none() && lost.pending.is_empty());
    let status =
        until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Unreachable);
    assert!(status.unreachable_since_ms.is_some(), "{status:?}");
    let later = near.api().subscribe(&[api::Topic::Panes]).snapshot().clone();
    let held = later.panes.iter().find(|pane| pane.pane == far_pane);
    assert_eq!(held.map(api::Pane::state), Some(api::PaneState::Unreachable), "{later:?}");

    let typed = client.ask(send(&far_pane, "echo never"));
    assert_eq!(typed.outcome(), api::Outcome::NotSent, "{:?}", typed.answer);

    let _holding = link(&near, &far, &mut near_log, 2);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);
    let back = near.api().subscribe(&[api::Topic::Panes]).snapshot().clone();
    let back = back.panes.iter().find(|pane| pane.pane == far_pane).map(api::Pane::state);
    assert_eq!(back, Some(before), "its state again once the far daemon caught it up");
}

#[test]
fn a_link_catching_up_reopens_the_helpers_after_two_parent_reopens() {
    let near = Daemon::start_held();
    let far = daemon();
    let parent = shell_on(&far, "parent");
    let mut near_control = near.connect();
    let mut far_control = far.connect();
    make(
        &mut near_control,
        proto::pane_request::Create {
            quiet: true,
            ..helper("p2", &parent, among_helpers("t2", "helpers"))
        },
    );
    let mut api = near.api();
    api.subscribe(&[api::Topic::Panes]);
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    let far_machine = identity(&far);
    until_machine(&[&near, &far], &mut api, &far_machine, api::SourceState::Current);

    cut(holding, &mut near_log, &mut far_log, 1);
    expect(&mut far_control, confirmed_close_request(&parent, &["p2"]), proto::Outcome::Done);
    let closed = snapshot(&mut far_control)
        .closed
        .into_iter()
        .find(|pane| pane.pane == parent)
        .expect("the far daemon remembered its closing");
    let told = proto::pane_request::MakerClosed {
        parent: parent.clone(),
        called: Some(closed.callsign),
        number: closed.closing,
        at_ms: Some(closed.closed_at_ms),
    };
    expect(
        &mut near_control,
        pane(proto::pane_request::Request::ParentClosed(told)),
        proto::Outcome::Done,
    );
    // How long the helper's pane may have an agent still to come, then `helpers.settle`.
    near.advance(Duration::from_secs(30));
    until("the helper to rest", || snapshot(&mut near_control).panes[0].rest.is_some(), ());
    near.advance(Duration::from_secs(10));
    let closed = snapshot(&mut near_control).closed;
    assert!(closed.iter().any(|pane| pane.pane == "p2" && pane.closed_with_parent), "{closed:?}");
    let reopen = |operation: &str| {
        let reopened = far.api().ask(on_pane(Pane::Reopen(api::ReopenPane {
            operation: operation.to_string(),
            pane: parent.clone(),
            ..api::ReopenPane::default()
        })));
        assert_eq!(reopened.outcome(), api::Outcome::Done, "{:?}", reopened.answer);
    };
    reopen("reopen-parent");
    expect(&mut far_control, confirmed_close_request(&parent, &["p2"]), proto::Outcome::Done);
    reopen("reopen-parent-again");

    let _holding = link(&near, &far, &mut near_log, 2);
    let back = api.event_matching("the helper to reopen", |event| {
        matches!(event.event.as_ref(), Some(Event::PaneAppeared(appeared))
            if appeared.pane.as_ref().is_some_and(|pane| pane.pane == "p2"))
    });
    let helper = pane_in(&back).expect("the reopened helper's record");
    assert!(helper.orphan.is_none());
    assert!(helper.quiet && helper.hidden);
}

/// Passes the link through, until the near daemon carries a `pane.new` across: that is passed on,
/// and then the link is cut before anything comes back, the first time only.
struct CutAfterCarriedNewPane {
    cut: AtomicBool,
    /// The pane to wait for before the cut, or `None` to lose the request with the link.
    pane_name: Option<&'static str>,
}

impl zeno_harness::Pump for CutAfterCarriedNewPane {
    fn carry(&self, mut client: UnixStream, daemon: &Path) {
        use proto::connection::{receive, send};
        use proto::peer_frame::Frame;

        let mut upstream = UnixStream::connect(daemon).unwrap();
        let hello = receive::<proto::Hello>(&mut client).unwrap().unwrap();
        send(&mut upstream, &hello).unwrap();
        let welcome = receive::<proto::HelloAnswer>(&mut upstream).unwrap().unwrap();
        send(&mut client, &welcome).unwrap();
        let cutting = Arc::new(AtomicBool::new(false));
        let (mut back, mut back_to) = (upstream.try_clone().unwrap(), client.try_clone().unwrap());
        let returning = Arc::clone(&cutting);
        std::thread::spawn(move || {
            while let Ok(Some(frame)) = receive::<proto::PeerFrame>(&mut back) {
                if returning.load(Ordering::SeqCst) {
                    continue;
                }
                if send(&mut back_to, &frame).is_err() {
                    break;
                }
            }
            let _ = back.shutdown(Shutdown::Both);
            let _ = back_to.shutdown(Shutdown::Both);
        });
        while let Ok(Some(frame)) = receive::<proto::PeerFrame>(&mut client) {
            let carries_a_new_pane = matches!(&frame.frame, Some(Frame::Api(carried))
            if !carried.yours && api::Request::decode(carried.frame.as_slice()).is_ok_and(|r| {
                matches!(r.request, Some(api::request::Request::Pane(api::PaneRequest {
                    request: Some(Pane::New(_)),
                })))
            }));
            let cut_now = carries_a_new_pane && !self.cut.swap(true, Ordering::SeqCst);
            if cut_now {
                cutting.store(true, Ordering::SeqCst);
                if self.pane_name.is_none() {
                    break;
                }
            }
            if send(&mut upstream, &frame).is_err() {
                break;
            }
            if cut_now {
                // Wait until the far daemon has created the pane before cutting the link, rather
                // than sleeping a fixed duration that can lose to a loaded machine.
                until(
                    "the far daemon to make the pane before cutting the link",
                    || {
                        Api::connect(daemon)
                            .subscribe(&[api::Topic::Panes])
                            .snapshot()
                            .panes
                            .iter()
                            .any(|pane| pane.name.as_deref() == self.pane_name)
                    },
                    || format!("far daemon never created pane {:?}", self.pane_name),
                );
                break;
            }
        }
        let _ = upstream.shutdown(Shutdown::Both);
        let _ = client.shutdown(Shutdown::Both);
    }
}

/// The card's second proof: the link drops after a `pane.new` crossed it and before its answer
/// came back, so the answer is unknown; the pane was made; and asking again with the same
/// operation id once the link is back is answered with that pane, made once.
#[test]
fn a_link_dropped_mid_request_answers_unknown_and_a_retry_makes_nothing_twice() {
    let (near, far) = (daemon(), daemon());
    let far_machine = identity(&far);
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        Arc::new(CutAfterCarriedNewPane {
            cut: AtomicBool::new(false),
            pane_name: Some("lost-answer"),
        }),
    );
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&near);
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);

    let new_there = || {
        new_pane(api::NewPane {
            operation: "lost-1".to_string(),
            machine: far_machine.clone(),
            name: "lost-answer".to_string(),
            ..api::NewPane::default()
        })
    };
    let asked = client.ask(new_there());
    assert_eq!(asked.outcome(), api::Outcome::Unknown, "{:?}", asked.answer);
    let made_there = || {
        far.api()
            .subscribe(&[api::Topic::Panes])
            .snapshot()
            .clone()
            .panes
            .into_iter()
            .filter(|pane| pane.name.as_deref() == Some("lost-answer"))
    };
    assert_eq!(made_there().count(), 1, "the far daemon made it though its answer was lost");

    // The window still holds the link, so the near daemon dials again.
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);
    let again = client.ask(new_there());
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(made(&again).pane, made_there().next().unwrap().pane);
    assert_eq!(made_there().count(), 1, "and made once");
}

/// A repeat goes where the first request went, whatever the pane's type says by then, and while
/// that machine cannot be asked, nobody can say that nothing happened.
#[test]
fn a_typed_pane_whose_answer_was_lost_is_asked_for_where_it_was_first_sent() {
    let (near, far) = (daemon(), daemon());
    let far_machine = identity(&far);
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        Arc::new(CutAfterCarriedNewPane {
            cut: AtomicBool::new(false),
            pane_name: Some("lost-typed"),
        }),
    );
    let mut control = near.connect();
    make(&mut control, create("first", in_new_tab("t1")));
    // An app's SSH configuration is what makes a daemon the workstation's.
    crate::machine_links::set(&mut control, Vec::new(), false);
    crate::workspace::put(&mut control, "window-1", &["t1"]);
    let type_that = |runs: &str| {
        format!(
            "return {{ content = 'shell', {runs}
                args = {{ file = {{ type = 'file', optional = true }} }} }}"
        )
    };
    let (by_file, at_home) = (type_that(""), type_that("run_on = 'workstation',"));
    for daemon in [&near, &far] {
        let code = with_types(&[("moves", by_file.as_str())]);
        pushed(&mut daemon.connect(), code, &serde_json::Value::Null);
        make_of_type(&mut daemon.connect(), "warm", "user.moves");
    }
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&near);
    let holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);

    let file = serde_json::json!({ "daemon": far_machine, "path": "/tmp/notes" });
    let open = || {
        new_pane(api::NewPane {
            operation: "lost-typed".to_string(),
            r#type: Some("user.moves".to_string()),
            args_json: serde_json::json!({ "file": file }).to_string(),
            name: "lost-typed".to_string(),
            // Enough that two readings of one request seldom hold them in the same order.
            env: (0..8).map(|n| (format!("NUMBER_{n}"), n.to_string())).collect(),
            ..api::NewPane::default()
        })
    };
    let asked = client.ask(open());
    assert_eq!(asked.outcome(), api::Outcome::Unknown, "{:?}", asked.answer);

    // Each daemon answers what it holds of a name only once it has read the new code.
    pushed(
        &mut control,
        with_types(&[("moves", at_home.as_str()), ("read", "return { content = 'shell' }")]),
        &serde_json::Value::Null,
    );
    make_of_type(&mut control, "read", "user.read");
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);
    drop((holding, relay));
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Unreachable);
    let cut_off = client.ask(open());
    assert_eq!(cut_off.outcome(), api::Outcome::Unknown, "{:?}", cut_off.answer);

    // The first link, the one dialed again after the cut, and this one.
    let _holding = link(&near, &far, &mut near_log, 3);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);
    let again = client.ask(open());
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    let named = |daemon: &Daemon| {
        let held = snapshot(&mut daemon.connect()).panes;
        let named = held.into_iter().filter(|pane| pane.name.as_deref() == Some("lost-typed"));
        named.map(|pane| pane.pane).collect::<Vec<_>>()
    };
    assert_eq!((named(&near), named(&far)), (Vec::new(), vec![made(&again).pane]));
}

/// A refusal of a repeat says that no pane was made, so the program may put the cause right and
/// ask under the same id, as after any refusal.
#[test]
fn an_open_refused_when_it_is_asked_for_again_can_be_put_right_under_the_same_id() {
    let (near, far) = (daemon(), daemon());
    let far_machine = identity(&far);
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        Arc::new(CutAfterCarriedNewPane { cut: AtomicBool::new(false), pane_name: None }),
    );
    let (newer, older) = (
        "return { content = 'shell', args = { file = 'file',
            note = { type = 'string', optional = true } } }",
        "return { content = 'shell', args = { file = 'file' } }",
    );
    for (daemon, text) in [(&near, newer), (&far, older)] {
        let types = with_types(&[("noted", text), ("read", "return { content = 'shell' }")]);
        pushed(&mut daemon.connect(), types, &serde_json::Value::Null);
        make_of_type(&mut daemon.connect(), "read", "user.read");
    }
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&near);
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);

    let file = serde_json::json!({ "daemon": far_machine, "path": "/tmp/notes" });
    let open = |arguments: serde_json::Value| {
        new_pane(api::NewPane {
            operation: "put-right".to_string(),
            r#type: Some("user.noted".to_string()),
            args_json: arguments.to_string(),
            ..api::NewPane::default()
        })
    };
    let with_note = || open(serde_json::json!({ "file": file, "note": "hello" }));
    let lost = client.ask(with_note());
    assert_eq!(lost.outcome(), api::Outcome::Unknown, "{:?}", lost.answer);
    until_machine(&[&near, &far], &mut client, &far_machine, api::SourceState::Current);
    let refused = client.ask(with_note());
    assert_eq!(refused.outcome(), api::Outcome::Refused, "{:?}", refused.answer);
    let put_right = client.ask(open(serde_json::json!({ "file": file })));
    assert_eq!(put_right.outcome(), api::Outcome::Done, "{:?}", put_right.answer);
}

/// A pane request carried to the far daemon reaches it under the near daemon's name, so the far
/// daemon keeps each near client's operation ids apart: two clients using one id make two panes.
#[test]
fn two_clients_of_the_near_daemon_keep_their_operation_ids_apart_on_the_far_one() {
    let (near, far) = (daemon(), daemon());
    let far_machine = identity(&far);
    let mut watching = near.api();
    watching.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    until_machine(&[&near, &far], &mut watching, &far_machine, api::SourceState::Current);

    let ask_as = |client: &str| {
        let mut api = Api::connect_as(
            near.socket_path(),
            api::Client { name: client.to_string(), version: "1".to_string() },
        );
        api.ask(new_pane(api::NewPane {
            operation: "same".to_string(),
            machine: far_machine.clone(),
            ..api::NewPane::default()
        }))
    };
    let (first, second) = (ask_as("one"), ask_as("two"));
    assert_eq!((first.outcome(), second.outcome()), (api::Outcome::Done, api::Outcome::Done));
    assert_ne!(made(&first).pane, made(&second).pane);
}

/// A far daemon from before pane types: the link still carries messages, its machine is not in the
/// near API, and the near daemon says why in its log.
struct OldProtocol;

impl zeno_harness::Pump for OldProtocol {
    fn carry(&self, mut client: UnixStream, daemon: &Path) {
        use proto::connection::{receive, send};
        let mut upstream = UnixStream::connect(daemon).unwrap();
        let hello = receive::<proto::Hello>(&mut client).unwrap().unwrap();
        send(&mut upstream, &hello).unwrap();
        let mut welcome = receive::<proto::HelloAnswer>(&mut upstream).unwrap().unwrap();
        if let Some(proto::hello_answer::Answer::Welcome(welcome)) = welcome.answer.as_mut() {
            welcome.protocol.as_mut().unwrap().minor = proto::version::OLDEST_LINKED - 1;
        }
        send(&mut client, &welcome).unwrap();
        let (mut back, mut back_to) = (upstream.try_clone().unwrap(), client.try_clone().unwrap());
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut back, &mut back_to);
            let _ = back_to.shutdown(Shutdown::Both);
        });
        let _ = std::io::copy(&mut client, &mut upstream);
        let _ = upstream.shutdown(Shutdown::Both);
    }
}

/// The feed between daemons is under the daemon protocol's version rule. A daemon whose API is
/// a breaking minor away, which the other would refuse as a program, still shows its panes
/// there and sees the other's, in both directions.
#[test]
fn panes_cross_a_link_between_daemons_a_breaking_api_minor_apart() {
    let near = daemon();
    let said = [("ZENO_DAEMON_API_SAID", "0.3")];
    let far = Daemon::start_with(zeno_harness::built_daemon(), &said);
    assert!(api::version::understands(&api::Version { major: 0, minor: 3 }).is_err());
    assert!(api::version::serves(&api::Version { major: 0, minor: 3 }).is_err());
    make(&mut far.connect(), create("far-pane", in_new_tab("far-tab")));
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let _holding = link(&near, &far, &mut near_log, 1);

    // The near daemon reads a Welcome that says 0.3, and serves a Hello that says it.
    until_some("the near daemon to show the far pane", || {
        let seen = near.api().subscribe(&[api::Topic::Panes]).snapshot().clone();
        seen.panes.iter().any(|held| held.pane == "far-pane").then_some(())
    });
    let reading = r#""event":"daemon.api.link_reading""#;
    let logged = far_log.logged_until(reading, crate::linked::LINKING);
    assert!(logged.iter().any(|line| line.line.contains(reading)), "the far daemon reads too");
    let refused = near_log.logged_until(r#""event":"daemon.api.refused""#, Duration::ZERO);
    assert!(refused.iter().all(|line| !line.line.contains("daemon.api.refused")));
}

#[test]
fn a_far_daemon_too_old_to_link_to_keeps_its_link_and_stays_out_of_the_near_api() {
    let (near, far) = (daemon(), daemon());
    let relay = zeno_harness::Relay::start(far.root(), far.socket_path(), Arc::new(OldProtocol));
    let mut near_log = following(&near);
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
    near_log.logged_until("daemon.api.link_too_old", crate::linked::LINKING);

    let snapshot = near.api().subscribe(&[api::Topic::Machines]).snapshot().clone();
    assert_eq!(snapshot.machines.len(), 1, "the near daemon alone: {snapshot:?}");
}

/// The card's proof for stage 3b, on one machine: two agents on the far daemon talk in a group
/// kept there, which no member here has joined. A client of the near daemon sees the group, its
/// members and every post, pages its history through the near daemon, and sees a group made
/// while the link was down once the link is back.
#[test]
fn a_client_of_the_near_daemon_follows_a_conversation_kept_on_the_far_one() {
    use crate::linked::{join, msg, named, post as post_as, read};

    let (near, far) = (daemon(), daemon());
    let far_machine = identity(&far);
    let mut far_control = far.connect();
    join(&mut far_control, &named("builder"), "builder", "pair");
    join(&mut far_control, &named("critic"), "critic", "pair");
    // Each reads first, as an agent does, or the guard holds its post.
    let say = |control: &mut Control, author: &str, group: &str, body: &str| {
        read(control, &named(author));
        expect(control, post_as(&named(author), Some(group), &[], body), proto::Outcome::Done);
    };
    say(&mut far_control, "builder", "pair", "rebased");

    let mut client = near.api();
    client.subscribe(&[api::Topic::Messages]);
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    let made = client.event_matching("the far group", |event| {
        matches!(&event.event, Some(Event::GroupMade(made))
            if made.group.as_ref().is_some_and(|group| group.group == "pair@far"))
    });
    let Some(Event::GroupMade(api::GroupMade { group: Some(pair) })) = made.event else {
        unreachable!()
    };
    assert_eq!(pair.home.as_ref().map(|home| home.daemon.as_str()), Some(far_machine.as_str()));
    assert_eq!(pair.members, ["builder@far", "critic@far"], "in this daemon's names");
    assert_eq!(
        made.source.as_ref().map(|source| source.daemon.as_str()),
        Some(far_machine.as_str())
    );

    let posts = |client: &mut Api, group: &str| -> Vec<String> {
        let asked = client.ask(history(group, 0, 0));
        assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
        assert_eq!(asked.page().group, group);
        asked
            .page()
            .entries
            .iter()
            .filter_map(|entry| match &entry.what {
                Some(api::entry::What::Post(post)) => {
                    Some(format!("{}: {}", post.author, post.body))
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        posts(&mut client, "pair@far"),
        ["builder@far: rebased"],
        "paged from the far daemon"
    );

    say(&mut far_control, "critic", "pair", "looks good");
    client.event_matching("the far post", |event| {
        matches!(&event.event, Some(Event::Logged(logged)) if logged.group == "pair@far"
            && matches!(&logged.entry.as_ref().and_then(|entry| entry.what.clone()),
                Some(api::entry::What::Post(post)) if post.author == "critic@far" && post.body == "looks good"))
    });

    cut(holding, &mut near_log, &mut far_log, 1);
    // Made outright: a join of a name no group has asks the unreachable near daemon first.
    let later = proto::msg_request::Request::GroupNew(proto::msg_request::GroupNew {
        group: "later".to_string(),
        policy: None,
        paused: false,
        ..Default::default()
    });
    expect(&mut far_control, msg(&named("scout"), later), proto::Outcome::Done);
    join(&mut far_control, &named("scout"), "scout", "later");
    say(&mut far_control, "scout", "later", "while you were away");
    let _holding = link(&near, &far, &mut near_log, 2);
    client.event_matching("the group made while the link was down", |event| {
        matches!(&event.event, Some(Event::GroupMade(made))
            if made.group.as_ref().is_some_and(|group| group.group == "later@far" && group.latest >= 2))
    });
    assert_eq!(posts(&mut client, "later@far"), ["scout@far: while you were away"]);

    let delete = proto::msg_request::Request::GroupDelete(proto::msg_request::GroupDelete {
        group: "later".to_string(),
    });
    let person = proto::msg_request::Caller::default();
    expect(&mut far_control, msg(&person, delete), proto::Outcome::Done);
    client.event_matching("the far group deleted", |event| {
        matches!(&event.event, Some(Event::GroupDeleted(deleted)) if deleted.group == "later@far")
    });
}

/// A participant named apart from its pane is placed beside its name: the far daemon's own API
/// gives its pane and daemon, and the near daemon passes them on under the near names, so a client
/// ties a member and a post's author to a pane without taking the name apart.
#[test]
fn a_member_and_an_author_come_with_their_pane_and_daemon_across_a_link() {
    use crate::linked::{join, named, post as post_as, read};

    let (near, far) = (daemon(), Daemon::start_detecting());
    let far_machine = identity(&far);
    let mut far_control = far.connect();
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    let in_p1 = proto::msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    join(&mut far_control, &in_p1, "builder", "pair");
    join(&mut far_control, &named("critic"), "critic", "pair");
    read(&mut far_control, &in_p1);
    let posted = post_as(&in_p1, Some("pair"), &["critic"], "rebased");
    expect(&mut far_control, posted, proto::Outcome::Done);

    let placed = |name: &str, pane: Option<&str>| api::Participant {
        name: name.to_string(),
        pane: pane.map(str::to_string),
        daemon: far_machine.clone(),
    };
    let own = far.api().subscribe(&[api::Topic::Messages]).snapshot().groups.clone();
    assert_eq!(
        own[0].participants,
        [placed("builder", Some("p1")), placed("critic", None)],
        "the far daemon's own account, by the far names"
    );

    let mut client = near.api();
    client.subscribe(&[api::Topic::Messages]);
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    let made = client.event_matching("the far group", |event| {
        matches!(&event.event, Some(Event::GroupMade(made))
            if made.group.as_ref().is_some_and(|group| group.group == "pair@far"))
    });
    let Some(Event::GroupMade(api::GroupMade { group: Some(pair) })) = made.event else {
        unreachable!()
    };
    assert_eq!(pair.members, ["builder@far", "critic@far"]);
    assert_eq!(pair.participants, [placed("builder@far", Some("p1")), placed("critic@far", None)]);

    let asked = client.ask(history("pair@far", 0, 0));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let post = asked.page().entries.iter().find_map(|entry| match &entry.what {
        Some(api::entry::What::Post(post)) => Some(post.clone()),
        _ => None,
    });
    let post = post.expect("the far post, paged from the far daemon");
    assert_eq!(post.author, "builder@far");
    assert_eq!(post.author_participant, Some(placed("builder@far", Some("p1"))));
    assert_eq!(post.to_participants, [placed("critic@far", None)]);
}

/// A member here joins a group kept on the far daemon, so this daemon holds a replica of it: a
/// client already subscribed is told the followed group is gone before it is told of the replica,
/// and the other way round once the member leaves, so it holds one group of that name throughout.
#[test]
fn a_followed_group_this_daemon_replicates_is_shown_once() {
    use crate::linked::{join, msg, named};

    let (near, far) = (daemon(), daemon());
    let far_machine = identity(&far);
    let mut far_control = far.connect();
    join(&mut far_control, &named("builder"), "builder", "pair");
    let mut near_log = following(&near);
    let mut client = near.api();
    client.subscribe(&[api::Topic::Messages]);
    let _holding = link(&near, &far, &mut near_log, 1);
    let about_pair = |client: &mut Api, what: &str| -> (&'static str, String) {
        let event = client.event_matching(what, |event| match &event.event {
            Some(Event::GroupMade(made)) => {
                made.group.as_ref().is_some_and(|group| group.group == "pair@far")
            }
            Some(Event::GroupDeleted(deleted)) => deleted.group == "pair@far",
            _ => false,
        });
        match event.event {
            Some(Event::GroupMade(made)) => ("made", made.group.unwrap().home.unwrap().daemon),
            _ => ("deleted", String::new()),
        }
    };
    assert_eq!(about_pair(&mut client, "the followed group"), ("made", far_machine.clone()));

    let mut near_control = near.connect();
    let joined = join(&mut near_control, &named("reviewer"), "reviewer", "pair@far");
    assert_eq!(joined, "pair@far");
    assert_eq!(about_pair(&mut client, "the followed group gone"), ("deleted", String::new()));
    assert_eq!(about_pair(&mut client, "the replica"), ("made", String::new()));
    let held = near.api().subscribe(&[api::Topic::Messages]).snapshot().clone();
    let held: Vec<_> = held.groups.iter().filter(|group| group.group == "pair@far").collect();
    assert_eq!(held.len(), 1, "once: {held:?}");

    let leave = proto::msg_request::Request::Leave(proto::msg_request::Leave {
        group: Some("pair@far".to_string()),
    });
    expect(&mut near_control, msg(&named("reviewer"), leave), proto::Outcome::Done);
    assert_eq!(about_pair(&mut client, "the replica gone"), ("deleted", String::new()));
    assert_eq!(about_pair(&mut client, "the followed group again"), ("made", far_machine));
}

/// A daemon holding a copy of a third machine's group shows another machine's daemon its own
/// groups alone over a channel of the link: never the copy, its posts, or where the human here
/// has read.
#[test]
fn a_channel_from_another_daemon_reads_only_the_groups_kept_here() {
    use crate::linked::{join, named, post as post_as, read};
    use proto::peer_frame::Frame;

    let (middle, third) = (daemon(), daemon());
    let mut third_control = third.connect();
    join(&mut third_control, &named("builder"), "builder", "pair");
    let mut middle_log = following(&middle);
    let _holding = link(&middle, &third, &mut middle_log, 1);
    let mut middle_control = middle.connect();
    assert_eq!(join(&mut middle_control, &named("reviewer"), "reviewer", "pair@far"), "pair@far");
    join(&mut middle_control, &named("reviewer"), "reviewer", "own");
    let person = proto::msg_request::Caller::default();
    join(&mut middle_control, &person, "@human", "own");
    read(&mut middle_control, &person);

    let (mut link, _) = proto::connection::connect(
        middle.socket_path(),
        proto::ConnectionKind::Peer,
        "a test posing as another daemon",
    )
    .unwrap();
    let introduce = proto::Introduce {
        name: "other".to_string(),
        you: "middle".to_string(),
        human_here: Some(false),
        ..proto::Introduce::default()
    };
    let introducing = proto::PeerFrame { frame: Some(Frame::Introduce(introduce)) };
    proto::connection::send(&mut link, &introducing).unwrap();
    let mut on_channel = |frame: Option<Vec<u8>>| -> Vec<u8> {
        if let Some(frame) = frame {
            let carried =
                proto::ApiFrame { channel: 1, yours: false, frame, end: false, carried: None };
            let frame = proto::PeerFrame { frame: Some(Frame::Api(carried)) };
            proto::connection::send(&mut link, &frame).unwrap();
        }
        loop {
            let frame = proto::connection::receive::<proto::PeerFrame>(&mut link).unwrap().unwrap();
            if let Some(Frame::Api(carried)) = frame.frame
                && carried.yours
                && carried.channel == 1
            {
                return carried.frame;
            }
        }
    };
    on_channel(Some(zeno_api::connection::hello(test_client()).encode_to_vec()));
    let mut ask = |request: api::request::Request| -> api::Answer {
        let request = api::Request { correlation: "c".to_string(), request: Some(request) };
        let mut answered = on_channel(Some(request.encode_to_vec()));
        loop {
            match api::DaemonMessage::decode(answered.as_slice()).unwrap().message {
                Some(api::daemon_message::Message::Answer(answer)) => return answer,
                _ => answered = on_channel(None),
            }
        }
    };
    let subscribed = ask(subscribe_to(&[api::Topic::Messages]));
    let Some(api::answer::Detail::Snapshot(snapshot)) = subscribed.detail else {
        panic!("{subscribed:?}")
    };
    let names: Vec<&str> = snapshot.groups.iter().map(|group| group.group.as_str()).collect();
    assert_eq!(names, ["own"], "the copy of the third machine's group is not this machine's");
    assert_eq!(snapshot.groups[0].human_place, None, "where the human here read is not told");
    let copied = ask(history("pair@far", 0, 0));
    assert_eq!(copied.refusal(), api::Refusal::NotFound, "{copied:?}");

    // A post in the copied group, then one in this machine's own: the channel hears the second
    // alone.
    let mut client = middle.api();
    client.subscribe(&[api::Topic::Messages]);
    read(&mut third_control, &named("builder"));
    let elsewhere = post_as(&named("builder"), Some("pair"), &[], "elsewhere");
    expect(&mut third_control, elsewhere, proto::Outcome::Done);
    client.event_matching(
        "the copy's post",
        |event| matches!(&event.event, Some(Event::Logged(logged)) if logged.group == "pair@far"),
    );
    read(&mut middle_control, &named("reviewer"));
    let here = post_as(&named("reviewer"), Some("own"), &[], "here");
    expect(&mut middle_control, here, proto::Outcome::Done);
    let heard = loop {
        let frame = on_channel(None);
        if let Some(api::daemon_message::Message::Event(event)) =
            api::DaemonMessage::decode(frame.as_slice()).unwrap().message
            && let Some(Event::Logged(logged)) = event.event
        {
            break logged.group;
        }
    };
    assert_eq!(heard, "own", "the copy's post never reached the channel");
}

/// Each of two linked daemons pages the other's group at the same time, many times over. Neither
/// holds its own messages while it waits for the other's page, so neither waits on the other.
#[test]
fn two_linked_daemons_page_each_others_groups_at_once() {
    use crate::linked::{join, named};

    let (near, far) = (daemon(), daemon());
    join(&mut far.connect(), &named("builder"), "builder", "there");
    join(&mut near.connect(), &named("critic"), "critic", "here");
    let mut near_log = following(&near);
    let mut near_client = near.api();
    near_client.subscribe(&[api::Topic::Messages]);
    let mut far_client = far.api();
    far_client.subscribe(&[api::Topic::Messages]);
    let _holding = link(&near, &far, &mut near_log, 1);
    let made_named = |client: &mut Api, what: &str, prefix: &'static str| -> String {
        let made = client.event_matching(what, |event| {
            matches!(&event.event, Some(Event::GroupMade(made))
                if made.group.as_ref().is_some_and(|group| group.group.starts_with(prefix)))
        });
        let Some(Event::GroupMade(api::GroupMade { group: Some(group) })) = made.event else {
            unreachable!()
        };
        group.group
    };
    let there = made_named(&mut near_client, "the far group, near", "there@");
    let here = made_named(&mut far_client, "the near group, far", "here@");

    let started = std::time::Instant::now();
    let paging =
        [(near.socket_path().to_path_buf(), there), (far.socket_path().to_path_buf(), here)].map(
            |(socket, group)| {
                std::thread::spawn(move || {
                    let mut client = Api::connect(&socket);
                    for _ in 0..20 {
                        let paged = client.ask(history(&group, 0, 0));
                        assert_eq!(paged.outcome(), api::Outcome::Done, "{:?}", paged.answer);
                    }
                })
            },
        );
    for pager in paging {
        pager.join().expect("each pages the other's group");
    }
    let took = started.elapsed();
    assert!(took < Duration::from_secs(20), "took {took:?}");
}

fn cancellable_compaction(pane: &str, operation: &str) -> api::request::Request {
    on_pane(Pane::Compact(api::CompactAgent {
        pane: pane.to_string(),
        guards: Some(api::Guards {
            operation: Some(operation.to_string()),
            ..api::Guards::default()
        }),
        ..api::CompactAgent::default()
    }))
}

fn cancel(operation: &str) -> api::request::Request {
    api::request::Request::Api(api::ApiRequest {
        request: Some(api::api_request::Request::Cancel(api::CancelOperation {
            operation: operation.to_string(),
        })),
    })
}

/// The operations `client` heard end, in order, up to and including `last`.
fn endings_through(client: &mut Api, last: &str) -> Vec<String> {
    let mut heard = Vec::new();
    client.event_matching(&format!("{last} to end"), |event| {
        let Some(Event::IntentEnded(ended)) = &event.event else { return false };
        heard.push(ended.operation.clone());
        ended.operation == last
    });
    heard
}

/// A verb's ending reaches every subscriber on both linked machines once, whichever was asked:
/// a program on the far machine compacting its own pane is heard near, and one near compacting
/// the far pane is heard far.
#[test]
fn a_verbs_ending_reaches_subscribers_on_both_linked_machines_once() {
    let near = daemon();
    let far = Daemon::start_detecting();
    let far_machine = identity(&far);
    make(&mut far.connect(), create("f1", in_new_tab("ft1")));
    far.run_agent("f1");
    far.set_agent_state("f1", proto::AgentState::Working);
    let mut near_watcher = near.api();
    near_watcher.subscribe(&[api::Topic::Panes, api::Topic::Machines]);
    let mut far_watcher = far.api();
    far_watcher.subscribe(&[api::Topic::Panes]);
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    near_watcher.event_matching("the far pane", |event| {
        pane_in(event).is_some_and(|pane| pane.pane == "f1")
    });
    until_machine(&[&near, &far], &mut near_watcher, &far_machine, api::SourceState::Current);

    // Events from two machines keep no order between them, so each ending is heard on both
    // sides before the next verb is asked; a second copy of one would come before the next.
    for (asked, operation) in [(&far, "far-asked"), (&near, "near-asked"), (&far, "last")] {
        let mut program = asked.api();
        let queued = program.ask(cancellable_compaction("f1", operation));
        assert!(queued.in_flight(), "{:?}", queued.answer);
        program.ask(cancel(operation));
        assert_eq!(endings_through(&mut far_watcher, operation), [operation], "heard far");
        assert_eq!(endings_through(&mut near_watcher, operation), [operation], "heard near");
    }
}

/// A program's guarded close of a linked pane is bound as a verb on the daemon it asked, so
/// `api.operation` on that daemon finds the operation and reports its ending.
#[test]
fn a_guarded_close_of_a_linked_pane_binds_its_operation_on_the_near_daemon() {
    let (near, far) = (daemon(), daemon());
    let far_machine = identity(&far);
    let far_pane = shell_on(&far, "far-guarded-close");
    let mut watcher = near.api();
    watcher.subscribe(&[api::Topic::Panes, api::Topic::Machines]);
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    watcher.event_matching("the far pane", |event| {
        pane_in(event).is_some_and(|pane| pane.pane == far_pane)
    });
    until_machine(&[&near, &far], &mut watcher, &far_machine, api::SourceState::Current);

    let mut program = near.api();
    let closed = program.ask(on_pane(Pane::Close(api::ClosePane {
        pane: far_pane.clone(),
        with_parent: false,
        guards: Some(api::Guards {
            operation: Some("cleanup".to_string()),
            ..api::Guards::default()
        }),
        ..Default::default()
    })));
    assert_eq!(closed.outcome(), api::Outcome::Done, "{:?}", closed.answer);

    let read = program.ask(super::verbs::read_operation("cleanup"));
    assert_eq!(read.outcome(), api::Outcome::Done, "{:?}", read.answer);
    let standing = super::verbs::operation_standing(&read);
    assert_eq!(standing.standing(), api::Standing::Done, "{standing:?}");
}
