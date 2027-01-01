use std::fs::DirBuilder;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use zeno_api as api;
use zeno_daemon_proto as proto;
use zeno_harness::requests::{
    attending_request, create, expect, in_new_tab, machine_link, make, pane, session, snapshot,
};
use zeno_harness::{Api, Control, Daemon, built_daemon, new_pane, until};

use crate::api_linked::LogsOnFailure;
use crate::plugins::saved_when;

pub(crate) struct Ssh {
    pub(crate) log: PathBuf,
    pub(crate) near: Daemon,
    pub(crate) far: Daemon,
}

impl Ssh {
    pub(crate) fn start() -> Ssh {
        Ssh::start_with(&[])
    }

    /// [`Ssh::start`], with more in the near daemon's environment.
    pub(crate) fn start_with(near_environment: &[(&str, &str)]) -> Ssh {
        Ssh::start_between(near_environment, &[])
    }

    /// [`Ssh::start`], with more in the environment of each daemon.
    pub(crate) fn start_between(
        near_environment: &[(&str, &str)],
        far_environment: &[(&str, &str)],
    ) -> Ssh {
        let far = Daemon::start_with(built_daemon(), far_environment);
        let ssh = far.root().join("ssh");
        std::os::unix::fs::symlink(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ssh-link"),
            &ssh,
        )
        .unwrap();
        let path = format!("{}:/usr/bin:/bin", far.root().display());
        let log = far.root().join("ssh-calls");
        let mut environment =
            vec![("PATH", path.as_str()), ("ZENO_TEST_SSH_LOG", log.to_str().unwrap())];
        environment.extend_from_slice(near_environment);
        let near = Daemon::start_with(built_daemon(), &environment);
        Ssh { log, near, far }
    }

    fn calls(&self, host: &str) -> usize {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter(|asked| *asked == host)
            .count()
    }

    pub(crate) fn machine(&self, host: &str) -> proto::SshMachine {
        proto::SshMachine {
            name: host.to_string(),
            host: host.to_string(),
            socket: Some(self.far.socket_path().to_str().unwrap().to_string()),
            ..proto::SshMachine::default()
        }
    }

    fn statuses(&self) -> api::Snapshot {
        Api::connect(self.near.socket_path())
            .subscribe(&[api::Topic::Machines, api::Topic::Panes])
            .snapshot()
            .clone()
    }
}

pub(crate) fn set(control: &mut Control, machines: Vec<proto::SshMachine>, retry_refused: bool) {
    expect(
        control,
        session(proto::session_request::Request::SetMachineLinks(proto::SetMachineLinks {
            machines,
            retry_refused,
            ..proto::SetMachineLinks::default()
        })),
        proto::Outcome::Done,
    );
}

/// A forward request to `near`, which must answer `outcome`, and the forwards it named.
fn forward(
    near: &Daemon,
    control: &mut Control,
    action: proto::forward_request::Action,
    outcome: proto::Outcome,
) -> Vec<proto::ForwardEntry> {
    let _logs = LogsOnFailure(&[near]);
    let (answer, entries) = forward_answered(control, action);
    let answered = answer.outcome();
    assert_eq!(answered, outcome, "the forward request answered {answered:?}: {}", answer.reason);
    entries
}

/// A forward request's answer, whatever it is, and the forwards it named.
fn forward_answered(
    control: &mut Control,
    action: proto::forward_request::Action,
) -> (proto::Answer, Vec<proto::ForwardEntry>) {
    let mut answer = control
        .ask(session(proto::session_request::Request::Forward(proto::ForwardRequest {
            action: Some(action),
        })))
        .answer;
    let entries = match answer.detail.take() {
        Some(proto::answer::Detail::Forwards(forwards)) => forwards.entries,
        _ => Vec::new(),
    };
    (answer, entries)
}

fn forward_from(target: &Path, reverse: bool) -> proto::forward_request::Action {
    use proto::forward_endpoint::Address;
    proto::forward_request::Action::Add(proto::ForwardSpec {
        machine: "devenv".into(),
        reverse,
        listen: Some(proto::ForwardEndpoint { address: Some(Address::Port(0)) }),
        target: Some(proto::ForwardEndpoint {
            address: Some(Address::Socket(target.to_str().unwrap().to_string())),
        }),
        expected_daemon_socket: None,
        opened_for_pane: None,
    })
}

/// What the other end sent before it shut down writing. A read that blocks is no good here: on
/// macOS 26.4.1 one on a Unix socket sometimes sleeps through that shutdown.
fn heard_to_the_end(server: &mut UnixStream) -> String {
    server.set_nonblocking(true).unwrap();
    let mut heard = Vec::new();
    zeno_harness::until_some("the end of what was sent", || match server.read_to_end(&mut heard) {
        Ok(_) => Some(()),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => None,
        Err(error) => panic!("could not read what was sent: {error}"),
    });
    server.set_nonblocking(false).unwrap();
    String::from_utf8(heard).unwrap()
}

fn forward_round_trip(listener: &UnixListener, port: u16) {
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut server =
        zeno_harness::until_some("the forwarded connection", || match listener.accept() {
            Ok((stream, _)) => Some(stream),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => None,
            Err(error) => panic!("could not accept the forwarded connection: {error}"),
        });
    client.write_all(b"ping").unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    assert_eq!(heard_to_the_end(&mut server), "ping");
    server.write_all(b"pong").unwrap();
    server.shutdown(Shutdown::Write).unwrap();
    let mut output = String::new();
    client.read_to_string(&mut output).unwrap();
    assert_eq!(output, "pong");
}

/// A link is up only once ssh can take requests over it: ssh binds the forwarded socket before
/// it makes the control file that forwards are asked through, and a forward asked for in between
/// was refused.
#[test]
fn a_forward_asked_for_as_a_link_comes_up_is_made() {
    use proto::forward_endpoint::Address;

    let ssh = Ssh::start_with(&[("ZENO_TEST_SSH_CONTROL_LATE", "0.5")]);
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("devenv")], false);
    machine_link(&mut control, "devenv");
    let add = proto::forward_request::Action::Add(proto::ForwardSpec {
        machine: "devenv".into(),
        reverse: false,
        listen: Some(proto::ForwardEndpoint { address: Some(Address::Port(0)) }),
        target: Some(proto::ForwardEndpoint { address: Some(Address::Port(3000)) }),
        ..proto::ForwardSpec::default()
    });
    forward(&ssh.near, &mut control, add, proto::Outcome::Done);
}

/// A pane's port is forwarded once for that pane: asking again shares the forward and says so,
/// and another pane's ask for the same port makes its own, since each goes when its pane closes.
#[test]
fn a_panes_port_forward_is_shared_with_that_pane_alone() {
    use proto::forward_endpoint::Address;

    let ssh = Ssh::start();
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("devenv")], false);
    let link = machine_link(&mut control, "devenv");
    let for_pane = |pane: &str| {
        proto::forward_request::Action::Add(proto::ForwardSpec {
            machine: "devenv".into(),
            reverse: false,
            listen: Some(proto::ForwardEndpoint { address: Some(Address::Port(0)) }),
            target: Some(proto::ForwardEndpoint { address: Some(Address::Port(3000)) }),
            expected_daemon_socket: Some(link.local_socket.clone()),
            opened_for_pane: Some(pane.to_string()),
        })
    };

    let made = forward(&ssh.near, &mut control, for_pane("p1"), proto::Outcome::Done);
    let again = forward(&ssh.near, &mut control, for_pane("p1"), proto::Outcome::AlreadySo);
    assert_eq!(again[0].id, made[0].id, "the same pane shares its forward");
    let other = forward(&ssh.near, &mut control, for_pane("p2"), proto::Outcome::Done);
    assert_ne!(other[0].id, made[0].id, "another pane gets a forward of its own");
    assert_eq!(other[0].spec.as_ref().unwrap().opened_for_pane.as_deref(), Some("p2"));
}

#[test]
fn concurrent_adds_return_the_same_fixed_forward() {
    use proto::forward_endpoint::Address;
    use proto::forward_request::{Action, List};

    let ssh = Ssh::start();
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("devenv")], false);
    machine_link(&mut control, "devenv");
    let private = ssh.near.root().join("private");
    DirBuilder::new().mode(0o700).create(&private).unwrap();
    let action = Action::Add(proto::ForwardSpec {
        machine: "devenv".into(),
        reverse: false,
        listen: Some(proto::ForwardEndpoint {
            address: Some(Address::Socket(private.join("listen").to_str().unwrap().into())),
        }),
        target: Some(proto::ForwardEndpoint { address: Some(Address::Port(3000)) }),
        expected_daemon_socket: None,
        opened_for_pane: None,
    });
    let concurrent = 6;
    let start = std::sync::Barrier::new(concurrent);
    let ids = std::thread::scope(|scope| {
        let callers: Vec<_> = (0..concurrent)
            .map(|_| {
                let mut caller = ssh.near.connect();
                let action = action.clone();
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    let (answer, mut entries) = forward_answered(&mut caller, action);
                    (answer.outcome(), entries.pop().unwrap().id)
                })
            })
            .collect();
        callers.into_iter().map(|caller| caller.join().unwrap()).collect::<Vec<_>>()
    });
    let entries =
        forward(&ssh.near, &mut control, Action::List(List::default()), proto::Outcome::Done);
    assert_eq!(entries.len(), 1);
    assert!(ids.iter().all(|(_, id)| *id == entries[0].id));
    let made = ids.iter().filter(|(outcome, _)| *outcome == proto::Outcome::Done).count();
    let shared = ids.iter().filter(|(outcome, _)| *outcome == proto::Outcome::AlreadySo).count();
    assert_eq!((made, shared), (1, concurrent - 1), "one add made it and the rest share it");
}

#[test]
fn user_forwards_keep_addresses_during_a_coordinator_handoff_and_close_by_id() {
    use proto::forward_endpoint::Address;
    use proto::forward_request::{Action, List};

    let mut ssh = Ssh::start();
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("devenv")], false);
    machine_link(&mut control, "devenv");
    let target = ssh.far.root().join("service.sock");
    let listener = UnixListener::bind(&target).unwrap();
    listener.set_nonblocking(true).unwrap();
    let created: Vec<_> = [false, true]
        .into_iter()
        .map(|reverse| {
            let entry = forward(
                &ssh.near,
                &mut control,
                forward_from(&target, reverse),
                proto::Outcome::Done,
            )
            .pop()
            .unwrap();
            let Some(Address::Port(port)) = entry.bound.unwrap().address else {
                panic!("the forward did not return a TCP port");
            };
            let port = u16::try_from(port).unwrap();
            forward_round_trip(&listener, port);
            (entry.id, port)
        })
        .collect();
    drop(control);
    assert_eq!(ssh.calls("devenv"), 1);

    let replaced = ssh.near.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
    let mut restored = ssh.near.connect();
    let listed = || Action::List(List { machine: Some("devenv".into()) });
    until(
        "both SSH forwards to reconnect",
        || {
            let found = forward(&ssh.near, &mut ssh.near.connect(), listed(), proto::Outcome::Done);
            found.len() == created.len() && found.iter().all(|entry| entry.active)
        },
        || format!("{:?}", ssh.statuses()),
    );
    for (id, port) in created {
        let found = forward(&ssh.near, &mut restored, listed(), proto::Outcome::Done);
        assert!(found.iter().any(|entry| {
            entry.id == id
                && entry.bound.as_ref().and_then(|end| end.address.as_ref())
                    == Some(&Address::Port(u32::from(port)))
        }));
        forward_round_trip(&listener, port);
        forward(&ssh.near, &mut restored, Action::Remove(id), proto::Outcome::Done);
        until(
            "the removed listener to close",
            || TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err(),
            || format!("port {port} is still listening"),
        );
    }
    assert!(forward(&ssh.near, &mut restored, listed(), proto::Outcome::Done).is_empty());
    assert_eq!(ssh.calls("devenv"), 2);
}

#[test]
fn a_reverse_unix_forward_rebinds_when_its_linked_daemon_is_replaced() {
    use proto::forward_endpoint::Address;
    use proto::forward_request::Action;

    let mut ssh = Ssh::start();
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("devenv")], false);
    machine_link(&mut control, "devenv");

    let private = ssh.far.root().join("forward");
    DirBuilder::new().mode(0o700).create(&private).unwrap();
    let forwarded = private.join("listen");
    let target = private.join("target");
    let listener = UnixListener::bind(&target).unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = |path: &Path| {
        Some(proto::ForwardEndpoint { address: Some(Address::Socket(path.display().to_string())) })
    };
    let entry = forward(
        &ssh.near,
        &mut control,
        Action::Add(proto::ForwardSpec {
            machine: "devenv".into(),
            reverse: true,
            listen: endpoint(&forwarded),
            target: endpoint(&target),
            expected_daemon_socket: None,
            opened_for_pane: None,
        }),
        proto::Outcome::Done,
    )
    .pop()
    .unwrap();
    assert_eq!(entry.bound, endpoint(&forwarded));

    let replaced = ssh.far.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
    let mut pending: Option<UnixStream> = None;
    let (mut client, mut server) = zeno_harness::until_some(
        "a reverse Unix connection to reach the target after handoff",
        || {
            if let Some(mut client) = pending.take() {
                if let Ok((server, _)) = listener.accept() {
                    return Some((client, server));
                }
                let mut byte = [0];
                if client
                    .read(&mut byte)
                    .is_err_and(|why| why.kind() == std::io::ErrorKind::WouldBlock)
                {
                    pending = Some(client);
                    return None;
                }
            }
            pending = UnixStream::connect(&forwarded).ok().inspect(|connected| {
                connected.set_nonblocking(true).unwrap();
            });
            None
        },
    );
    client.set_nonblocking(false).unwrap();
    client.write_all(b"it still works").unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    assert_eq!(heard_to_the_end(&mut server), "it still works");
}

/// The devenv as a machine named `name`, reached through `port` when one is given.
pub(crate) fn devenv_machine(
    name: &str,
    remote_home: &str,
    port: Option<u16>,
) -> proto::SshMachine {
    let mut options: Vec<_> = std::env::var("ZENO_DEVENV_SSH_OPTIONS")
        .expect("run the real SSH test through ./dev --ssh")
        .split_whitespace()
        .map(str::to_string)
        .collect();
    if let Some(port) = port {
        let flag = options.iter().position(|option| option == "-p").expect("a port to replace");
        options[flag + 1] = port.to_string();
    }
    options.extend(["-o".into(), format!("SetEnv=ZENO_HOME={remote_home}")]);
    proto::SshMachine {
        name: name.into(),
        host: std::env::var("ZENO_DEVENV_HOST").expect("the SSH tier names the test host"),
        options,
        socket: None,
    }
}

pub(crate) fn devenv_assets() -> proto::SshAssets {
    proto::SshAssets {
        linux: Some(zeno_harness::built_linux_daemons().display().to_string()),
        data: Some(zeno_harness::daemon_data().into()),
        ..proto::SshAssets::default()
    }
}

fn link_devenv(control: &mut Control, remote_home: &str) -> proto::MachineLinkInfo {
    expect(
        control,
        session(proto::session_request::Request::SetMachineLinks(proto::SetMachineLinks {
            machines: vec![devenv_machine("devenv", remote_home, None)],
            assets: Some(devenv_assets()),
            retry_refused: false,
        })),
        proto::Outcome::Done,
    );
    machine_link(control, "devenv")
}

const LINKED_OBSERVER: &[(&str, &str)] = &[
    ("plugin.toml", "name = \"observer\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
    (
        "init.lua",
        r#"
zeno.on("pane.state", function()
  zeno.store:set("local_heard", true)
end)
zeno.on({"pane.state", "pane.facts"}, { scope = "all" }, function(ev)
  local pane = zeno.pane(ev.pane)
  if ev.kind ~= "pane.state" or pane.state ~= "working" or not pane.facts then return end
  if pane.facts.model ~= "Probe" or not pane.work then return end
  zeno.store:set("heard", { pane = pane.pane, owned = pane.owned, model = pane.facts.model,
    work = pane.work.number, cost_usd = pane.facts.cost_usd })
end)
"#,
    ),
];

fn check_linked_report(near: &Daemon, far_socket: &Path, pane_id: &str) {
    let mut far = Control::connect(far_socket);
    let mut input = zeno_harness::Input::connect(far_socket);
    let mut type_line = |word: &str| {
        input.send(
            pane_id,
            proto::input_event::Input::Send(proto::input_event::Send {
                text: word.into(),
                enter: true,
                ..Default::default()
            }),
        );
    };
    type_line("working");
    until(
        "the typed turn to begin work",
        || {
            snapshot(&mut far).panes.iter().any(|pane| {
                pane.pane == pane_id
                    && pane.agent_state() == proto::AgentState::Working
                    && pane.work.is_some()
            })
        },
        String::new,
    );
    type_line("idle");
    until(
        "the linked agent to return idle",
        || {
            snapshot(&mut far)
                .panes
                .iter()
                .any(|pane| pane.pane == pane_id && pane.agent_state() == proto::AgentState::Idle)
        },
        String::new,
    );
    let mut client = near.api();
    client.subscribe(&[api::Topic::Panes]);
    let report = proto::pane_request::Report {
        pane: pane_id.into(),
        harness: "claude".into(),
        model: Some("Probe".into()),
        cost_usd: Some(1.25),
        state: Some(proto::AgentState::Working.into()),
        ..proto::pane_request::Report::default()
    };
    expect(&mut far, pane(proto::pane_request::Request::Report(report)), proto::Outcome::Done);
    let event = client.event_matching("the linked working pane and its facts", |event| {
        matches!(&event.event, Some(api::event::Event::PaneChanged(changed))
            if changed.pane.as_ref().is_some_and(|pane| pane.pane == pane_id
                && pane.state() == api::PaneState::Working
                && pane.facts.as_ref().is_some_and(|facts| facts.model == "Probe")))
    });
    let Some(api::event::Event::PaneChanged(changed)) = event.event else { unreachable!() };
    let published = changed.pane.unwrap();
    let saved = saved_when(near, "observer", "the mirrored pane.state", |saved| {
        saved["global"]["heard"].is_object()
    });
    assert_eq!(
        saved["global"]["heard"],
        serde_json::json!({
            "pane": pane_id, "owned": false, "model": "Probe", "cost_usd": 1.25,
            "work": published.work.unwrap().number,
        })
    );
    assert!(saved["global"].get("local_heard").is_none());
}

fn linked_daemons_with_plugins(plugins: &[(&str, &[(&str, &str)])]) -> (Daemon, Daemon) {
    let far = Daemon::start_detecting();
    let ssh = far.root().join("ssh");
    std::os::unix::fs::symlink(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ssh-link"),
        &ssh,
    )
    .unwrap();
    let path = format!("{}:/usr/bin:/bin", far.root().display());
    let log = far.root().join("ssh-calls");
    let near = Daemon::start_with_plugins_and_environment(
        built_daemon(),
        plugins,
        &[("PATH", &path), ("ZENO_TEST_SSH_LOG", log.to_str().unwrap())],
    );
    let machine = proto::SshMachine {
        name: "devenv".into(),
        host: "devenv".into(),
        socket: Some(far.socket_path().display().to_string()),
        ..proto::SshMachine::default()
    };
    set(&mut near.connect(), vec![machine], false);
    (near, far)
}

#[test]
fn only_scope_all_hears_a_linked_panes_state_and_reads_its_new_record() {
    let (near, far) = linked_daemons_with_plugins(&[("observer", LINKED_OBSERVER)]);
    let mut far_control = far.connect();
    make(&mut far_control, create("linked-agent", in_new_tab("agent-tab")));
    far.run_agent("linked-agent");
    let mut client = near.api();
    until(
        "the linked idle pane",
        || {
            client.ask(zeno_harness::read_pane("linked-agent", None)).outcome()
                == api::Outcome::Done
        },
        String::new,
    );
    check_linked_report(&near, far.socket_path(), "linked-agent");
}

#[test]
fn a_linked_pane_uses_the_observers_harness_settings() {
    const INIT: &str = r#"
zeno.on("pane.facts", { scope = "all" }, function(ev)
  local pane = zeno.pane(ev.pane)
  local model = pane and pane.facts and pane.facts.model
  if model and pane.pane == "linked-agent" and model:find("^Scoped settings ") then
    zeno.set_record("observations", "model", model)
  end
end)
"#;
    let observer = [
        ("plugin.toml", "name = \"observer\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        ("init.lua", INIT),
    ];
    let barrier = [
        ("plugin.toml", "name = \"sentinel\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        ("init.lua", INIT),
    ];
    let (near, far) =
        linked_daemons_with_plugins(&[("observer", &observer), ("sentinel", &barrier)]);
    let mut near_control = near.connect();
    let set_enabled = |control: &mut Control, enabled| {
        let settings = serde_json::json!({ "harness": { "claude": {
            "observer": { "enabled": enabled }
        } } });
        expect(
            control,
            session(proto::session_request::Request::SetPlugins(
                proto::session_request::SetPlugins {
                    settings_json: settings.to_string(),
                    ..Default::default()
                },
            )),
            proto::Outcome::Done,
        );
    };
    set_enabled(&mut near_control, false);
    let mut far_control = far.connect();
    make(&mut far_control, create("linked-agent", in_new_tab("agent-tab")));
    far.run_agent("linked-agent");
    let report = |control: &mut Control, model: &str| {
        expect(
            control,
            pane(proto::pane_request::Request::Report(proto::pane_request::Report {
                pane: "linked-agent".into(),
                harness: "claude".into(),
                model: Some(model.into()),
                ..Default::default()
            })),
            proto::Outcome::Done,
        );
    };

    let mut events = near.api();
    until(
        "the observer to see the linked agent",
        || {
            events.ask(zeno_harness::read_pane("linked-agent", None)).outcome()
                == api::Outcome::Done
        },
        String::new,
    );
    events.subscribe(&[api::Topic::Plugins]);
    report(&mut far_control, "Scoped settings disabled");
    let plugin_saw = |event: &api::Event, plugin: &str, model: &str| {
        matches!(&event.event, Some(api::event::Event::PluginRecordSet(record))
            if record.plugin == plugin && record.key == "model"
                && record.value.as_ref().is_some_and(|value|
                    serde_json::Value::from(value.clone()) == model))
    };
    events.event_matching("the unscoped plugin to hear the linked report", |event| {
        plugin_saw(event, "sentinel", "Scoped settings disabled")
    });
    let mut reader = near.api();
    assert!(
        reader
            .subscribe(&[api::Topic::Plugins])
            .snapshot()
            .plugin_records
            .iter()
            .all(|record| record.plugin != "observer"),
        "a linked pane with the disabled harness reached the observer"
    );

    set_enabled(&mut near_control, true);
    report(&mut far_control, "Scoped settings enabled");
    events.event_matching("the scoped plugin to hear the next linked report", |event| {
        plugin_saw(event, "observer", "Scoped settings enabled")
    });
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn a_plugin_on_the_laptop_hears_the_devenv_pane_state_and_reads_its_record() {
    let near =
        Daemon::start_detecting_with_plugins(built_daemon(), &[("observer", LINKED_OBSERVER)]);
    let mut control = near.connect();
    let remote_home = format!("/tmp/zeno-lua-event-test-{}", std::process::id());
    let link = link_devenv(&mut control, &remote_home);
    let remote = zeno_ssh::Remote::at_master(link.control_socket);
    let fixture = std::fs::read(near.agent_path()).unwrap();
    remote
        .shell_on(
            &format!("cat > {remote_home}/claude && chmod 700 {remote_home}/claude"),
            &fixture,
        )
        .unwrap();
    let manifest = zeno_harness::fake_agent_manifest("claude");
    remote.shell_on(&format!("mkdir -p {remote_home}/agent-detection && cat > {remote_home}/agent-detection/claude.toml"), manifest.as_bytes()).unwrap();

    let mut far = Control::connect(Path::new(&link.local_socket));
    let mut client = near.api();
    let machine = until_source(&mut client);
    let asked = client.ask(new_pane(api::NewPane {
        operation: "linked-agent-observation".into(),
        machine,
        run: format!("exec {remote_home}/claude"),
        ..api::NewPane::default()
    }));
    assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    let Some(api::answer::Detail::Made(made)) = asked.answer.detail else {
        panic!("the answer names no pane: {:?}", asked.answer);
    };
    let pane_id = made.pane;
    until(
        "the fake agent to read idle",
        || {
            snapshot(&mut far)
                .panes
                .iter()
                .any(|pane| pane.pane == pane_id && pane.agent_state() == proto::AgentState::Idle)
        },
        String::new,
    );
    check_linked_report(&near, Path::new(&link.local_socket), &pane_id);

    expect(
        &mut control,
        session(proto::session_request::Request::StopLinkedDaemon(proto::StopLinkedDaemon {
            name: "devenv".into(),
            local_socket: link.local_socket,
        })),
        proto::Outcome::Done,
    );
}

fn until_source(client: &mut Api) -> String {
    let mut daemon = None;
    until(
        "the devenv daemon's source",
        || {
            let view = client.subscribe(&[api::Topic::Machines]);
            daemon =
                view.snapshot().machines.iter().find(|machine| machine.name == "devenv").and_then(
                    |machine| machine.source.as_ref().map(|source| source.daemon.clone()),
                );
            daemon.is_some()
        },
        String::new,
    );
    daemon.unwrap()
}

#[test]
#[ignore = "needs a devenv container; run through ./dev --ssh"]
fn forwards_and_copy_use_the_configured_master_in_devenv() {
    use proto::forward_endpoint::Address;
    use proto::forward_request::Action;

    let near = Daemon::start_built();
    let mut control = near.connect();
    let remote_home = format!("/tmp/zeno-forward-test-{}", std::process::id());
    let link = link_devenv(&mut control, &remote_home);
    let remote = zeno_ssh::Remote::at_master(link.control_socket);
    let target = near.root().join("upstream");
    let listener = UnixListener::bind(&target).unwrap();
    listener.set_nonblocking(true).unwrap();
    let reverse = forward(&near, &mut control, forward_from(&target, true), proto::Outcome::Done)
        .pop()
        .unwrap();
    let Some(Address::Port(remote_port)) = reverse.bound.unwrap().address else {
        panic!("reverse forward did not return a TCP port");
    };
    let host_ip = remote
        .shell("set -- $(hostname -I); printf '%s' \"$1\"")
        .unwrap()
        .parse::<Ipv4Addr>()
        .unwrap();
    assert!(!host_ip.is_loopback());
    let connect = zeno_ssh::quoted(&format!("exec 3<> /dev/tcp/{host_ip}/{remote_port}"));
    assert!(
        remote.shell(&format!("timeout 2 bash -c {connect}")).is_err(),
        "the reverse listener accepts a TCP connection on {host_ip}:{remote_port}"
    );
    let local = forward(
        &near,
        &mut control,
        Action::Add(proto::ForwardSpec {
            machine: "devenv".into(),
            reverse: false,
            listen: Some(proto::ForwardEndpoint { address: Some(Address::Port(0)) }),
            target: Some(proto::ForwardEndpoint { address: Some(Address::Port(remote_port)) }),
            expected_daemon_socket: None,
            opened_for_pane: None,
        }),
        proto::Outcome::Done,
    )
    .pop()
    .unwrap();
    let Some(Address::Port(local_port)) = local.bound.unwrap().address else {
        panic!("local forward did not return a TCP port");
    };
    forward_round_trip(&listener, u16::try_from(local_port).unwrap());

    let cli = built_daemon().with_file_name("zeno");
    let uploaded = format!("devenv:{remote_home}/copy [literal] 'name'");
    let source = near.root().join("source * 'name'");
    let destination = near.root().join("result");
    let cp = |from: &str, to: &str| {
        let output = std::process::Command::new(&cli)
            .args(["cp", from, to])
            .env("ZENO_HOME", near.root())
            .env("ZENO_DAEMON_SOCKET", near.socket_path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    for bytes in [b"\x00\xff\r\n".as_slice(), b"".as_slice()] {
        std::fs::write(&source, bytes).unwrap();
        cp(source.to_str().unwrap(), &uploaded);
        cp(&uploaded, destination.to_str().unwrap());
        assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    }

    expect(
        &mut control,
        session(proto::session_request::Request::StopLinkedDaemon(proto::StopLinkedDaemon {
            name: "devenv".into(),
            local_socket: link.local_socket,
        })),
        proto::Outcome::Done,
    );
}

#[test]
fn two_apps_share_the_link_and_a_successor_restores_it_without_either_app() {
    let mut ssh = Ssh::start();
    let mut far = ssh.far.connect();
    make(&mut far, create("remote-pane", in_new_tab("remote-tab")));
    let mut first_app = ssh.near.connect();
    let mut second_app = ssh.near.connect();
    let machines = vec![ssh.machine("devenv")];
    set(&mut first_app, machines.clone(), false);
    let first = machine_link(&mut first_app, "devenv");
    set(&mut second_app, machines, false);
    let second = machine_link(&mut second_app, "devenv");
    assert_eq!(first, second);
    drop((first_app, second_app));

    let visible = || ssh.statuses().panes.iter().any(|pane| pane.pane == "remote-pane");
    until("the API to see the remote pane after both apps close", visible, || {
        format!("{:?}", ssh.statuses())
    });
    assert_eq!(ssh.calls("devenv"), 1);

    let replaced = ssh.near.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{replaced:?}");
    let visible = || ssh.statuses().panes.iter().any(|pane| pane.pane == "remote-pane");
    until("the successor to see the remote pane", visible, || format!("{:?}", ssh.statuses()));
    assert_eq!(machine_link(&mut ssh.near.connect(), "devenv"), first);
    assert_eq!(ssh.calls("devenv"), 2, "the successor opened one tunnel");

    let mut client = Api::connect(ssh.near.socket_path());
    client.subscribe(&[api::Topic::Panes, api::Topic::Machines]);
    set(&mut ssh.near.connect(), Vec::new(), false);
    client.event_matching("the removed machine", |event| {
        matches!(event.event, Some(api::event::Event::MachineRemoved(_)))
    });
    let current = ssh.statuses();
    assert!(current.machine_links.is_empty());
    assert!(current.panes.iter().all(|pane| pane.pane != "remote-pane"));
    assert!(snapshot(&mut far).panes.iter().any(|pane| pane.pane == "remote-pane"));
    assert!(!Path::new(&first.control_socket).exists());
}

/// A linked daemon built before pane types is shown as too old, and none of its panes cross the
/// link, until a newer app replaces it (`docs/contracts.md`, section 6.5).
#[test]
fn a_linked_daemon_older_than_pane_types_is_shown_too_old_and_shares_no_panes() {
    let ssh = Ssh::start_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.31")]);
    make(&mut ssh.far.connect(), create("remote-pane", in_new_tab("remote-tab")));
    set(&mut ssh.near.connect(), vec![ssh.machine("devenv")], false);

    let link = || ssh.statuses().machine_links.into_iter().find(|link| link.name == "devenv");
    let too_old = || link().is_some_and(|link| link.state() == api::MachineLinkState::TooOld);
    until("the link to read too old", too_old, || format!("{:?}", ssh.statuses()));
    let detail = link().unwrap().detail;
    assert!(detail.contains("speaks protocol 1.31, before 1.32"), "{detail}");
    // Proving a negative: a daemon of this build shows a linked pane within milliseconds.
    std::thread::sleep(Duration::from_secs(1));
    let seen = ssh.statuses();
    assert!(seen.panes.iter().all(|pane| pane.pane != "remote-pane"), "{:?}", seen.panes);
    assert!(link().is_some_and(|link| link.state() == api::MachineLinkState::TooOld));
}

#[test]
fn login_refusals_reach_the_api_and_wait_for_a_new_configuration() {
    let ssh = Ssh::start();
    let machines = ["auth", "changed-key", "offline"].map(|host| ssh.machine(host)).to_vec();
    set(&mut ssh.near.connect(), machines.clone(), false);
    let snapshot = zeno_harness::until_some("an offline retry and both login refusals", || {
        let snapshot = ssh.statuses();
        let refused = |host: &str, state| {
            snapshot.machine_links.iter().any(|link| link.name == host && link.state() == state)
        };
        (ssh.calls("offline") >= 2
            && refused("auth", api::MachineLinkState::AuthenticationFailed)
            && refused("changed-key", api::MachineLinkState::HostKeyFailed))
        .then_some(snapshot)
    });
    let for_host =
        |host: &str| snapshot.machine_links.iter().find(|link| link.name == host).unwrap();
    let auth = for_host("auth");
    assert_eq!(auth.detail, "auth: Permission denied (publickey).");
    let host_key = for_host("changed-key");
    assert_eq!(host_key.detail, "Host key verification failed.");
    assert_eq!(ssh.calls("auth"), 1);
    assert_eq!(ssh.calls("changed-key"), 1);

    set(&mut ssh.near.connect(), machines, true);
    until(
        "both refused logins to try again",
        || ssh.calls("auth") == 2 && ssh.calls("changed-key") == 2,
        || format!("{:?}", ssh.statuses()),
    );
}

#[test]
fn an_inbound_peer_without_a_home_declaration_does_not_move_the_human() {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    let mut log = following(&daemon);
    let _peer = introduce(daemon.socket_path(), false);
    wait_for_peers(&mut log, 1);
    let reply = proto::msg_request::Request::GroupNew(proto::msg_request::GroupNew {
        group: "desk".to_string(),
        ..proto::msg_request::GroupNew::default()
    });
    expect(
        &mut control,
        proto::request::Service::Msg(proto::MsgRequest { caller: None, request: Some(reply) }),
        proto::Outcome::Done,
    );
}

#[test]
fn a_dialer_learns_the_home_from_its_peers_reply() {
    let ssh = Ssh::start();
    let mut logged = following(&ssh.near);
    let previous = introduce(ssh.near.socket_path(), true);
    wait_for_peers(&mut logged, 1);
    drop(previous);

    // The dialer already learned a remote home. Its new peer hosts the app.
    set(&mut ssh.far.connect(), Vec::new(), false);
    let mut near = ssh.near.connect();
    set(&mut near, vec![ssh.machine("devenv")], false);
    wait_for_peers(&mut logged, 2);
    expect(
        &mut near,
        proto::request::Service::Msg(proto::MsgRequest {
            caller: None,
            request: Some(proto::msg_request::Request::GroupNew(proto::msg_request::GroupNew {
                group: "desk".to_string(),
                ..proto::msg_request::GroupNew::default()
            })),
        }),
        proto::Outcome::Done,
    );
    assert!(snapshot(&mut ssh.far.connect()).human.iter().any(|notice| notice.group == "desk"));
}

#[test]
fn an_attending_app_keeps_its_home_when_the_other_coordinator_is_headless() {
    let ssh = Ssh::start();
    set(&mut ssh.near.connect(), vec![ssh.machine("offline")], false);
    let (_stream, reply) = introduce_as(
        ssh.near.socket_path(),
        proto::Introduce {
            name: "visiting".to_string(),
            you: "here".to_string(),
            human_here: Some(true),
            home_claim_id: Some("~".to_string()),
            home_attended: true,
            overlay_features: Vec::new(),
        },
    );
    assert!(reply.home_claim_id.as_deref().is_some_and(|id| id < "~"));
    assert_eq!(reply.human_here, Some(false));
}

#[test]
fn two_coordinators_do_not_both_defer_the_human_home_to_their_peer() {
    let ssh = Ssh::start();
    let path = format!("{}:/usr/bin:/bin", ssh.far.root().display());
    let other = Daemon::start_with(
        built_daemon(),
        &[("PATH", &path), ("ZENO_TEST_SSH_LOG", ssh.log.to_str().unwrap())],
    );
    let mut first_log = following(&ssh.near);
    let mut second_log = following(&other);
    let mut first_window = ssh.near.connect();
    let mut second_window = other.connect();
    expect(&mut first_window, attending_request(), proto::Outcome::Done);
    expect(&mut second_window, attending_request(), proto::Outcome::Done);
    let mut outgoing = ssh.machine("second");
    outgoing.socket = Some(other.socket_path().display().to_string());
    let mut incoming = ssh.machine("first");
    incoming.socket = Some(ssh.near.socket_path().display().to_string());
    set(&mut ssh.near.connect(), vec![outgoing], false);
    set(&mut other.connect(), vec![incoming], false);
    wait_for_peers(&mut first_log, 2);
    wait_for_peers(&mut second_log, 2);
    drop((first_window, second_window));
    until(
        "both daemons to register their windows closing",
        || {
            [&ssh.near, &other]
                .into_iter()
                .all(|daemon| !snapshot(&mut daemon.connect()).presence.unwrap().attended)
        },
        || "a window is still attending".to_string(),
    );

    create_human_group(&ssh.near, "from-first");
    create_human_group(&other, "from-second");
    let groups = |daemon: &Daemon| {
        snapshot(&mut daemon.connect())
            .human
            .into_iter()
            .filter(|notice| notice.group.starts_with("from-"))
            .count()
    };
    let first = groups(&ssh.near);
    let second = groups(&other);
    assert!((first, second) == (2, 0) || (first, second) == (0, 2), "{first}, {second}");
}

fn create_human_group(daemon: &Daemon, group: &str) {
    expect(
        &mut daemon.connect(),
        proto::request::Service::Msg(proto::MsgRequest {
            caller: None,
            request: Some(proto::msg_request::Request::GroupNew(proto::msg_request::GroupNew {
                group: group.to_string(),
                ..proto::msg_request::GroupNew::default()
            })),
        }),
        proto::Outcome::Done,
    );
}

fn following(daemon: &Daemon) -> Control {
    let mut log = daemon.connect();
    expect(
        &mut log,
        session(proto::session_request::Request::FollowLog(proto::session_request::FollowLog {
            after: None,
        })),
        proto::Outcome::Done,
    );
    log
}

fn wait_for_peers(log: &mut Control, count: usize) {
    let linked = log.logged_times_until("msg.peer.linked", count, zeno_harness::PATIENCE);
    assert!(linked.iter().filter(|line| line.line.contains("msg.peer.linked")).count() >= count);
}

fn introduce(socket: &Path, human_here: bool) -> UnixStream {
    introduce_as(
        socket,
        proto::Introduce {
            name: "visiting".to_string(),
            you: "here".to_string(),
            human_here: Some(human_here),
            ..proto::Introduce::default()
        },
    )
    .0
}

fn introduce_as(socket: &Path, hello: proto::Introduce) -> (UnixStream, proto::Introduce) {
    let (mut stream, _) =
        proto::connection::connect(socket, proto::ConnectionKind::Peer, "test peer").unwrap();
    let frame = proto::peer_frame::Frame::Introduce(hello);
    proto::connection::send(&mut stream, &proto::PeerFrame { frame: Some(frame) }).unwrap();
    let reply: proto::PeerFrame = proto::connection::receive(&mut stream).unwrap().unwrap();
    let Some(proto::peer_frame::Frame::Introduce(reply)) = reply.frame else {
        panic!("expected a peer introduction, got {reply:?}");
    };
    (stream, reply)
}

/// What the far daemon detects with, by agent id: where each manifest in use came from and
/// what it shadows, and what it refused.
fn far_harnesses(far: &Daemon) -> proto::Harnesses {
    let asked = expect(
        &mut far.connect(),
        session(proto::session_request::Request::ReadHarnesses(
            proto::session_request::ReadHarnesses {},
        )),
        proto::Outcome::Done,
    );
    match asked.answer.detail {
        Some(proto::answer::Detail::Harnesses(harnesses)) => harnesses,
        other => panic!("ReadHarnesses answered {other:?}"),
    }
}

fn in_use<'a>(harnesses: &'a proto::Harnesses, id: &str) -> Option<&'a proto::LoadedManifest> {
    harnesses.manifests.iter().find(|manifest| manifest.id == id)
}

fn manifest(id: &str, version: &str) -> String {
    format!(
        "id = \"{id}\"\nversion = \"{version}\"\nmin_engine_version = 1\n\n[[rules]]\n\
         id = \"t\"\nstate = \"working\"\ncontains = [\"{id}\"]\n"
    )
}

/// A far daemon whose home is the far machine's, reached by a near daemon's managed link
/// through a stand-in ssh that runs commands in that home.
struct ManagedLink {
    far: Daemon,
    near: Daemon,
}

impl ManagedLink {
    /// The far daemon starts with `files` in its home, by path under `~/.zeno/`.
    fn start(files: &[(&str, &str)]) -> ManagedLink {
        let far = Daemon::start_with_files(files);
        let far_home = far.root().join("home");
        let far_socket = proto::install::socket_path(&far_home.join(".zeno"));
        std::fs::create_dir_all(far_socket.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(far.socket_path(), &far_socket).unwrap();
        let ssh = far.root().join("ssh");
        std::os::unix::fs::symlink(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ssh-link"),
            &ssh,
        )
        .unwrap();
        let path = format!("{}:/usr/bin:/bin", far.root().display());
        let log = far.root().join("ssh-calls");
        let near = Daemon::start_with(
            built_daemon(),
            &[
                ("ZENO_DAEMON_OVERRIDES_LOOK_MS", "100"),
                ("PATH", &path),
                ("ZENO_TEST_SSH_LOG", log.to_str().unwrap()),
                ("ZENO_TEST_FAR_HOME", far_home.to_str().unwrap()),
                ("ZENO_TEST_HELD_QUERY", far.root().join("held-query").to_str().unwrap()),
            ],
        );
        ManagedLink { far, near }
    }

    /// Reconnects while the link's first environment query hangs, and returns the link the second
    /// connection made once it is up, with that query still hanging.
    fn reconnected_while_connecting(&self, control: &mut Control) -> proto::MachineLinkInfo {
        let held = self.far.root().join("held-query");
        std::fs::create_dir(&held).unwrap();
        std::fs::write(held.join("hold"), "").unwrap();
        self.configure(None);
        until("the query to hang", || held.join("waiting").exists(), String::new);

        reconnect(control, "devenv", proto::Outcome::Done);

        machine_link(control, "devenv")
    }

    /// Lets the hanging query answer, and gives the connection that asked time to act on it.
    fn answer_held_query(&self) {
        let held = self.far.root().join("held-query");
        std::fs::remove_file(held.join("hold")).unwrap();
        until("the query to answer", || held.join("answered").exists(), String::new);
        // Proving a negative: a connection goes on within milliseconds of its answer.
        std::thread::sleep(Duration::from_millis(500));
    }

    fn masters_opened(&self) -> usize {
        std::fs::read_to_string(self.far.root().join("ssh-calls"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn far_home(&self) -> PathBuf {
        self.far.root().join("home")
    }

    /// Configures the near daemon's link, with `harnesses` to sync when given.
    fn configure(&self, harnesses: Option<&Path>) {
        self.configure_with(harnesses, None);
    }

    fn configure_with(&self, harnesses: Option<&Path>, packages: Option<&Path>) {
        let path = |path: Option<&Path>| path.map(|path| path.to_string_lossy().into_owned());
        expect(
            &mut self.near.connect(),
            session(proto::session_request::Request::SetMachineLinks(proto::SetMachineLinks {
                machines: vec![proto::SshMachine {
                    name: "devenv".to_string(),
                    host: "devenv".to_string(),
                    ..proto::SshMachine::default()
                }],
                assets: Some(proto::SshAssets {
                    harnesses: path(harnesses),
                    packages: path(packages),
                    ..proto::SshAssets::default()
                }),
                retry_refused: false,
            })),
            proto::Outcome::Done,
        );
    }
}

/// A managed SSH link copies this machine's harness directories into the far machine's synced
/// directory, where its daemon detects them below its own: a directory the far machine already
/// had under the same id stays there, untouched and in use, with the synced copy listed as what
/// it shadows. An edit and a removal here reach the far daemon without saving the
/// configuration. Turning the sync off removes the copied directories.
#[test]
fn a_managed_link_syncs_harness_directories_below_the_far_machine_s_own() {
    let own_widget = manifest("widget", "2");
    let link = ManagedLink::start(&[("harnesses/widget/manifest.toml", &own_widget)]);
    let (far, far_home) = (&link.far, link.far_home());
    let laptop = link.near.root().join("home/.zeno/harnesses");
    for (path, text) in [
        ("gadget/manifest.toml", manifest("gadget", "1")),
        (
            "gadget/adapter.toml",
            "contract = 1\nname = \"Gadget\"\n[install]\nthen = [\"Restart it.\"]\n".to_string(),
        ),
        ("widget/manifest.toml", manifest("widget", "1")),
    ] {
        let path = laptop.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let configure = |harnesses: Option<&Path>| link.configure(harnesses);
    configure(Some(&laptop));

    let synced = far_home.join(".zeno/synced/harnesses");
    let shown = |path: PathBuf| path.display().to_string();
    let harnesses = zeno_harness::until_some("the far daemon to detect the synced gadget", || {
        let harnesses = far_harnesses(far);
        in_use(&harnesses, "gadget")
            .is_some_and(|gadget| gadget.source() == proto::ManifestSource::Synced)
            .then_some(harnesses)
    });
    let gadget = in_use(&harnesses, "gadget").unwrap();
    assert_eq!(gadget.origin, shown(synced.join("gadget")));
    assert_eq!(gadget.adapter, "Gadget");
    let widget = in_use(&harnesses, "widget").unwrap_or_else(|| panic!("{harnesses:?}"));
    assert_eq!(widget.source(), proto::ManifestSource::Directory, "{widget:?}");
    assert_eq!(widget.origin, shown(far_home.join(".zeno/harnesses/widget")));
    assert!(
        widget.shadowed.iter().any(|shadowed| shadowed.source() == proto::ManifestSource::Synced
            && shadowed.origin == shown(synced.join("widget"))),
        "{widget:?}"
    );
    assert_eq!(
        std::fs::read_to_string(far_home.join(".zeno/harnesses/widget/manifest.toml")).unwrap(),
        own_widget,
        "the far machine's own directory is untouched"
    );

    // The copy includes files the local manifest loader does not need.
    std::fs::write(laptop.join("gadget/release-note.txt"), "new file").unwrap();
    until(
        "the far daemon's machine to receive an added file",
        || synced.join("gadget/release-note.txt").exists(),
        || shown(synced.clone()),
    );

    // The same size as before: the far daemon tells a new sync from the last by its stamp.
    std::fs::write(laptop.join("gadget/manifest.toml"), manifest("gadget", "2")).unwrap();
    until(
        "the far daemon to detect the edited gadget",
        || in_use(&far_harnesses(far), "gadget").is_some_and(|gadget| gadget.version == "2"),
        || format!("{:?}", in_use(&far_harnesses(far), "gadget")),
    );

    std::fs::remove_dir_all(laptop.join("gadget")).unwrap();
    until(
        "the removed gadget to leave the far daemon",
        || in_use(&far_harnesses(far), "gadget").is_none(),
        || format!("{:?}", far_harnesses(far)),
    );
    assert!(synced.join("widget/manifest.toml").is_file());

    configure(None);
    until("the synced directory to be removed", || !synced.exists(), || shown(synced.clone()));
    std::fs::write(laptop.join("widget/manifest.toml"), manifest("widget", "3")).unwrap();
    until(
        "the near daemon to detect the edit after sync was disabled",
        || in_use(&far_harnesses(&link.near), "widget").is_some_and(|widget| widget.version == "3"),
        || format!("{:?}", far_harnesses(&link.near)),
    );
    assert!(!synced.exists(), "local edits must not copy files while syncing is off");
    let widget = in_use(&far_harnesses(far), "widget").cloned();
    assert_eq!(
        widget.map(|widget| widget.source()),
        Some(proto::ManifestSource::Directory),
        "the far machine's own widget stays in use"
    );
}

/// A managed link copies the harness directories of this machine's installed packages into the
/// far machine's synced packages directory, where its daemon detects each as its package's, and
/// takes them away there once none is installed here.
#[test]
fn a_managed_link_syncs_installed_packages_harness_directories() {
    let link = ManagedLink::start(&[]);
    let (far, far_home) = (&link.far, link.far_home());
    let packages = far.root().join("laptop-packages");
    let widgets = packages.join("widgets");
    for (path, text) in [
        (
            ".zeno-package",
            "name = \"widgets\"\nsource = \"/src/widgets\"\n\
             commit = \"0123456789abcdef0123456789abcdef01234567\"\n"
                .to_string(),
        ),
        ("harnesses/gadget/manifest.toml", manifest("gadget", "1")),
        ("plugins/greeter/init.lua", "print('hi')\n".to_string()),
    ] {
        let path = widgets.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    link.configure_with(None, Some(&packages));

    let synced = far_home.join(".zeno/synced/packages");
    let harnesses =
        zeno_harness::until_some("the far daemon to detect the package's gadget", || {
            let harnesses = far_harnesses(far);
            in_use(&harnesses, "gadget")
                .is_some_and(|gadget| gadget.source() == proto::ManifestSource::Package)
                .then_some(harnesses)
        });
    let gadget = in_use(&harnesses, "gadget").unwrap();
    assert_eq!(gadget.package, "widgets@0123456789ab");
    assert_eq!(gadget.origin, synced.join("widgets/harnesses/gadget").display().to_string());
    assert!(!synced.join("widgets/plugins").exists(), "plugins go by the plugin push");

    std::fs::remove_dir_all(&widgets).unwrap();
    link.configure_with(None, Some(&packages));
    until(
        "the synced packages to be removed",
        || !synced.exists() && in_use(&far_harnesses(far), "gadget").is_none(),
        || format!("{:?}", far_harnesses(far)),
    );
}

/// What `near` says of each SSH machine it is configured to reach, by name.
fn links(control: &mut Control) -> std::collections::BTreeMap<String, proto::MachineLinkStatus> {
    let asked = proto::session_request::Request::ListMachineLinks(proto::ListMachineLinks {});
    let answer = control.ask(session(asked)).answer;
    let Some(proto::answer::Detail::MachineLinks(links)) = answer.detail else {
        panic!("the daemon did not list its links: {}", answer.reason);
    };
    links.links.into_iter().map(|link| (link.name.clone(), link)).collect()
}

fn reconnect(control: &mut Control, name: &str, outcome: proto::Outcome) {
    let asked = proto::ReconnectMachineLink { name: name.to_string() };
    expect(control, session(proto::session_request::Request::ReconnectMachineLink(asked)), outcome);
}

#[test]
fn reconnecting_opens_one_more_master_at_the_same_socket_and_keeps_forwards() {
    let ssh = Ssh::start();
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("devenv")], false);
    let mut asking = ssh.near.connect();
    let mut connected = || {
        let mut link = None;
        until(
            "the link to connect",
            || {
                link = links(&mut asking).remove("devenv").filter(|link| link.state == "connected");
                link.is_some()
            },
            || format!("{:?}", ssh.statuses().machine_links),
        );
        link.unwrap()
    };
    let before = connected();
    assert_eq!((before.host.as_str(), before.detail.as_str()), ("devenv", ""));
    let master = std::fs::read_to_string(&before.control_socket).expect("the stand-in's master");
    let upstream = ssh.near.root().join("upstream");
    let _listening = UnixListener::bind(&upstream).unwrap();
    let action = forward_from(&upstream, false);
    let kept = forward(&ssh.near, &mut control, action, proto::Outcome::Done).pop().unwrap();

    reconnect(&mut control, "devenv", proto::Outcome::Done);

    let after = connected();
    assert_eq!(after.local_socket, before.local_socket, "bridges dial the path they were given");
    let replaced = std::fs::read_to_string(&after.control_socket).expect("a second master");
    assert_ne!(replaced, master, "the old master still holds the link");
    assert_eq!(ssh.calls("devenv"), 2, "one master before and one after");
    let list = proto::forward_request::Action::List(proto::forward_request::List::default());
    let listed = forward(&ssh.near, &mut control, list, proto::Outcome::Done).pop().unwrap();
    assert_eq!((listed.id, listed.bound), (kept.id, kept.bound));
    zeno_daemon_client::dial(
        Path::new(&after.local_socket),
        proto::ConnectionKind::Control,
        "test",
    )
    .expect("the far daemon answers at the same socket");
}

#[test]
fn a_refused_forward_is_reopened_while_its_master_still_answers() {
    let mut ssh = Ssh::start();
    let _logs = LogsOnFailure(&[&ssh.near]);
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("devenv")], false);
    let connected = |control: &mut Control| {
        zeno_harness::until_some("the link to connect", || {
            links(control).remove("devenv").filter(|link| link.state == "connected")
        })
    };
    let before = connected(&mut control);
    let master = std::fs::read_to_string(&before.control_socket).unwrap();
    let socket = Path::new(&before.local_socket);
    let stale = ssh.far.root().join("stale.sock");
    std::fs::hard_link(ssh.far.socket_path(), &stale).unwrap();
    std::fs::remove_file(socket).unwrap();
    std::os::unix::fs::symlink(&stale, socket).unwrap();
    assert!(
        std::process::Command::new(ssh.far.root().join("ssh"))
            .args(["-O", "check", "-S", &before.control_socket, "devenv"])
            .status()
            .unwrap()
            .success()
    );

    // The master still forwards to the old socket until the supervisor replaces it.
    ssh.far.kill();
    ssh.far.restart();
    assert_eq!(
        UnixStream::connect(&stale).unwrap_err().kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    until(
        "the forward to be rebuilt by a new master",
        || std::fs::read_to_string(&before.control_socket).is_ok_and(|current| current != master),
        || format!("{:?}", links(&mut control)),
    );
    let after = connected(&mut control);
    assert_eq!(after.local_socket, before.local_socket);
    zeno_daemon_client::dial(socket, proto::ConnectionKind::Control, "test").unwrap();
}

#[test]
fn reconnecting_tries_a_refused_login_again() {
    let ssh = Ssh::start();
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("auth")], false);
    let refused = |control: &mut Control, times: usize| {
        until(
            "the login to be refused",
            || {
                ssh.calls("auth") == times
                    && links(control)["auth"].state == "authentication_failed"
            },
            || format!("{:?}", ssh.statuses().machine_links),
        );
    };
    refused(&mut control, 1);
    let link = links(&mut control).remove("auth").unwrap();
    assert_eq!(link.detail, "auth: Permission denied (publickey).");
    assert_eq!((link.local_socket.as_str(), link.interface), ("", None));

    reconnect(&mut control, "auth", proto::Outcome::Done);
    refused(&mut control, 2);
    reconnect(&mut control, "elsewhere", proto::Outcome::NotThere);
}

#[test]
fn reconnecting_does_not_wait_for_a_connection_still_being_made() {
    let link = ManagedLink::start(&[]);
    let mut control = link.near.connect();
    let made = link.reconnected_while_connecting(&mut control);
    let far_home = link.far_home().join(".zeno").to_string_lossy().into_owned();
    assert_eq!(made.remote_home.as_deref(), Some(far_home.as_str()));
    let master = std::fs::read_to_string(&made.control_socket).expect("the stand-in's master");

    link.answer_held_query();

    assert_eq!(link.masters_opened(), 1, "the replaced connection opened a master");
    assert_eq!(std::fs::read_to_string(&made.control_socket).ok(), Some(master));
    assert_eq!(machine_link(&mut control, "devenv"), made);
    assert_eq!(links(&mut control)["devenv"].state, "connected");
}

/// Taking the lock ends whatever master is at the link's socket, so a connection that was replaced
/// must not take it even when nothing else holds it.
#[test]
fn a_connection_replaced_before_it_was_made_takes_no_lock() {
    let link = ManagedLink::start(&[]);
    let mut control = link.near.connect();
    let made = link.reconnected_while_connecting(&mut control);
    set(&mut control, vec![], false);
    let lock = Path::new(&made.control_socket).with_extension("lock");
    std::fs::remove_file(&lock).expect("the second connection's lock");

    link.answer_held_query();

    assert!(!lock.exists(), "the replaced connection took the link's lock");
    assert_eq!(link.masters_opened(), 1);
}
