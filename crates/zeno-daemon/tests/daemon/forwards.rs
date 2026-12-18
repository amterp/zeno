//! SSH forwards as a plugin and a program ask for them: `forward.add`, `forward.list`,
//! `forward.remove` and `forward.open`, over the stand-in ssh.

use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;

use api::forward_request::Request as Asked;
use serde_json::{Value, json};

use crate::machine_links::{Ssh, set};
use crate::support::*;
use crate::workspace::eval;

/// Two daemons joined by a managed link called `devenv`, and a connection to the near one.
fn linked(near_environment: &[(&str, &str)]) -> (Ssh, Control) {
    let ssh = Ssh::start_with(near_environment);
    let mut control = ssh.near.connect();
    set(&mut control, vec![ssh.machine("devenv")], false);
    machine_link(&mut control, "devenv");
    (ssh, control)
}

/// What became of the verb `call` asks for.
fn ended(control: &mut Control, call: &str) -> Value {
    eval(
        control,
        &format!(
            "local r = {call}
             return {{ outcome = r.outcome, reason = r.reason or '', already = r.already or false,
                       id = r.id or '', listen = r.listen or '', url = r.url or '',
                       message = r.message or '' }}"
        ),
    )
}

fn add(control: &mut Control, fields: &str) -> Value {
    ended(control, &format!("zeno.forward.add{{ await = true, {fields} }}"))
}

fn open(control: &mut Control, pane: &str, fields: &str) -> Value {
    ended(control, &format!("zeno.forward.open('{pane}', {{ await = true, {fields} }})"))
}

/// Every forward, with an empty list as an empty array.
fn listed(control: &mut Control) -> Vec<Value> {
    let found = eval(control, "return { rows = zeno.forward.list() }");
    found["rows"].as_array().cloned().unwrap_or_default()
}

fn how(ending: &Value) -> (&str, &str) {
    (ending["outcome"].as_str().unwrap(), ending["reason"].as_str().unwrap())
}

fn assert_says(ending: &Value, words: &str) {
    assert!(ending["message"].as_str().unwrap().contains(words), "{ending}");
}

/// A pane whose program listens on `count` ports of loopback, and those ports, lowest first.
fn a_server(daemon: &Daemon, pane: &str, count: usize) -> Vec<u32> {
    let program = format!(
        "exec perl -MIO::Socket::INET -e '@s = map {{ IO::Socket::INET->new(LocalAddr => \
         \"127.0.0.1\", Listen => 1) or die }} 1..{count}; sleep 600'"
    );
    let mut control = daemon.connect();
    let created = create(pane, in_new_tab(&format!("tab-of-{pane}")));
    make(&mut control, proto::pane_request::Create { command: Some(program), ..created });
    until_some("the pane's program to listen", || {
        let asked = proto::pane_request::ListenPorts { pane: pane.to_string() };
        let asked = crate::support::pane(proto::pane_request::Request::ListenPorts(asked));
        match control.ask(asked).answer.detail {
            Some(proto::answer::Detail::PanePorts(found)) if found.ports.len() == count => {
                Some(found.ports.into_iter().map(|found| found.port).collect())
            }
            _ => None,
        }
    })
}

/// Waits until `daemon` knows of a pane on the machine it is linked to.
fn until_seen(daemon: &Daemon, pane: &str) {
    let seen = || {
        let mut client = daemon.api();
        let held = client.subscribe(&[api::Topic::Panes]).snapshot().panes.clone();
        held.iter().any(|held| held.pane == pane)
    };
    until("the linked pane to be seen", seen, ());
}

fn asked(client: &mut Api, request: Asked) -> api::Answer {
    let request = api::ForwardRequest { request: Some(request) };
    client.ask(api::request::Request::Forward(request)).answer
}

fn forwarded(answer: &api::Answer) -> &api::Forwarded {
    match &answer.detail {
        Some(api::answer::Detail::Forwarded(forwarded)) => forwarded,
        _ => panic!("no forward in {answer:?}"),
    }
}

#[test]
fn a_plugin_adds_lists_and_removes_a_forward() {
    let (ssh, mut control) = linked(&[]);

    let made = add(&mut control, "machine = 'devenv', listen = 0, to = 3000");
    assert_eq!((how(&made), &made["already"]), (("done", ""), &json!(false)), "{made}");
    let (id, listen) = (made["id"].as_str().unwrap(), made["listen"].as_str().unwrap());
    assert!(listen.starts_with("127.0.0.1:") && !listen.ends_with(":0"), "{made}");
    assert_eq!(
        listed(&mut control),
        [json!({
            "id": id, "machine": "devenv", "reverse": false, "listen": listen,
            "to": "127.0.0.1:3000", "active": true, "detail": "",
        })]
    );
    assert_eq!(eval(&mut control, "return #zeno.forward.list('elsewhere')"), json!(0));

    let private = ssh.near.root().join("private");
    DirBuilder::new().mode(0o700).create(&private).unwrap();
    let socket = private.join("listen").display().to_string();
    let fixed = format!("machine = 'devenv', listen = '{socket}', to = 3000");
    let first = add(&mut control, &fixed);
    assert_eq!((how(&first), &first["listen"]), (("done", ""), &json!(socket)), "{first}");
    let again = add(&mut control, &fixed);
    assert_eq!((&again["id"], &again["already"]), (&first["id"], &json!(true)), "{again}");

    let remove = format!("zeno.forward.remove('{id}', {{ await = true }})");
    assert_eq!(how(&ended(&mut control, &remove)), ("done", ""));
    let left = listed(&mut control);
    assert_eq!((left.len(), &left[0]["id"]), (1, &first["id"]), "{left:?}");
    assert_eq!(how(&ended(&mut control, &remove)), ("refused", "invalid"));
}

#[test]
fn an_add_that_cannot_be_made_says_why_and_leaves_no_forward() {
    let (ssh, mut control) = linked(&[]);
    set(&mut control, vec![ssh.machine("devenv"), ssh.machine("offline")], false);

    let unknown = add(&mut control, "machine = 'nowhere', listen = 0, to = 3000");
    assert_eq!(how(&unknown), ("refused", "invalid"), "{unknown}");
    assert_says(&unknown, "nowhere");
    let neither = add(&mut control, "machine = 'devenv', listen = 0, to = 'a.sock'");
    assert_eq!(how(&neither), ("refused", "invalid"), "{neither}");
    assert_says(&neither, "a.sock");
    let down = add(&mut control, "machine = 'offline', listen = 0, to = 3000");
    assert_eq!(how(&down), ("gave_up", "unreachable"), "{down}");
    assert!(listed(&mut control).is_empty());
}

#[test]
fn opening_a_linked_panes_port_forwards_it_once_for_that_pane() {
    let (ssh, mut control) = linked(&[]);
    let port = a_server(&ssh.far, "server", 1)[0];
    until_seen(&ssh.near, "server");

    let opened = open(&mut control, "server", "");
    assert_eq!(how(&opened), ("done", ""), "{opened}");
    let listen = opened["listen"].as_str().unwrap();
    assert_eq!(opened["url"], json!(format!("http://{listen}/")));
    let rows = listed(&mut control);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["id"], opened["id"]);
    assert_eq!(rows[0]["to"], json!(format!("127.0.0.1:{port}")));
    assert_eq!(rows[0]["pane"], json!("server"));

    let again = open(&mut control, "server", &format!("port = {port}"));
    assert_eq!((&again["id"], &again["already"]), (&opened["id"], &json!(true)), "{again}");
    assert_eq!(again["url"], opened["url"]);
}

/// A window that saw the pane close before the forward was in the list found none to remove.
#[test]
fn a_pane_that_closes_while_its_port_is_being_forwarded_leaves_no_forward() {
    let (ssh, mut control) = linked(&[]);
    a_server(&ssh.far, "server", 1);
    until_seen(&ssh.near, "server");
    let (hold, holding) = (ssh.log.with_extension("hold"), ssh.log.with_extension("holding"));
    std::fs::write(&hold, "").unwrap();
    let (opened, shared) = std::thread::scope(|scope| {
        let opening = scope.spawn(|| open(&mut ssh.near.connect(), "server", ""));
        until("the forward to be under way", || holding.exists(), ());
        let sharing = scope.spawn(|| open(&mut ssh.near.connect(), "server", ""));
        // Usually long enough to find the first one's forward under way. One that is later finds
        // the pane gone, and is refused too.
        std::thread::sleep(std::time::Duration::from_millis(500));
        expect(&mut ssh.far.connect(), close_request("server"), proto::Outcome::Done);
        std::fs::remove_file(&hold).unwrap();
        (opening.join().unwrap(), sharing.join().unwrap())
    });
    assert_eq!(how(&opened), ("refused", "no_pane"), "{opened}");
    assert_eq!(shared["outcome"], json!("refused"), "{shared}");
    assert!(listed(&mut control).is_empty());
}

#[test]
fn a_port_of_a_pane_on_this_machine_is_reached_with_no_forward() {
    let (ssh, mut control) = linked(&[]);
    let port = a_server(&ssh.near, "server", 1)[0];

    let opened = open(&mut control, "server", "");
    assert_eq!(how(&opened), ("done", ""), "{opened}");
    assert_eq!(opened["url"], json!(format!("http://127.0.0.1:{port}/")));
    assert_eq!((&opened["id"], &opened["listen"]), (&json!(""), &json!("")));
    assert!(listed(&mut control).is_empty());
}

#[test]
fn a_pane_without_the_one_port_asked_for_is_refused_on_either_machine() {
    let (ssh, mut control) = linked(&[]);
    for (daemon, server, shell) in
        [(&ssh.near, "near-server", "near-shell"), (&ssh.far, "far-server", "far-shell")]
    {
        let ports = a_server(daemon, server, 2);
        make(&mut daemon.connect(), create(shell, in_new_tab(&format!("tab-of-{shell}"))));
        until_seen(&ssh.near, server);
        until_seen(&ssh.near, shell);

        let several = open(&mut control, server, "");
        assert_eq!(how(&several), ("refused", "invalid"), "{several}");
        assert_says(&several, &format!("{}, {}", ports[0], ports[1]));
        let named = open(&mut control, server, &format!("port = {}", ports[1]));
        assert_eq!(how(&named), ("done", ""), "{named}");
        let wrong = open(&mut control, server, "port = 1");
        assert_eq!(how(&wrong), ("refused", "cannot"), "{wrong}");
        let silent = open(&mut control, shell, "");
        assert_eq!(how(&silent), ("refused", "cannot"), "{silent}");
        assert_says(&silent, "no TCP listener");
    }
    assert_eq!(how(&open(&mut control, "nobody", "")), ("refused", "no_pane"));
    assert_eq!(listed(&mut control).len(), 1, "only the far pane's named port was forwarded");
}

#[test]
fn a_linked_daemon_too_old_to_say_a_panes_ports_gets_no_forward() {
    let (ssh, mut control) = linked(&[("ZENO_DAEMON_PEERS_SPEAK", "1.27")]);
    a_server(&ssh.far, "server", 1);
    until_seen(&ssh.near, "server");

    let refused = open(&mut control, "server", "");
    assert_eq!(how(&refused), ("refused", "peer_too_old"), "{refused}");
    assert!(listed(&mut control).is_empty());
}

/// Otherwise a plugin or a program on an SSH machine could open a port on the workstation.
#[test]
fn a_daemon_that_holds_no_ssh_links_refuses_every_forward() {
    let (ssh, mut control) = linked(&[]);
    a_server(&ssh.near, "server", 1);
    let mut far = ssh.far.connect();

    let refusals = [
        add(&mut far, "machine = 'devenv', listen = 0, to = 3000"),
        open(&mut far, "server", ""),
        ended(&mut far, "zeno.forward.remove('any', { await = true })"),
    ];
    for refused in refusals {
        assert_eq!(how(&refused), ("refused", "unsupported"), "{refused}");
    }
    let read = eval(
        &mut far,
        "local rows, reason = zeno.forward.list() return { none = rows == nil, reason = reason }",
    );
    assert_eq!(read, json!({ "none": true, "reason": "unsupported" }));
    let by_api = asked(&mut ssh.far.api(), Asked::List(api::ListForwards::default()));
    assert_eq!(by_api.refusal(), api::Refusal::Unsupported, "{by_api:?}");
    assert!(listed(&mut control).is_empty());
}

#[test]
fn a_program_adds_opens_lists_and_removes_forwards() {
    let (ssh, _control) = linked(&[]);
    let port = a_server(&ssh.far, "server", 1)[0];
    until_seen(&ssh.near, "server");
    let mut client = ssh.near.api();

    let request = api::AddForward {
        operation: "dev-server".into(),
        machine: "devenv".into(),
        listen: "0".into(),
        to: "3000".into(),
        ..api::AddForward::default()
    };
    let made = asked(&mut client, Asked::Add(request.clone()));
    assert_eq!(made.outcome(), api::Outcome::Done, "{made:?}");
    let repeated = asked(&mut client, Asked::Add(request));
    assert_eq!(repeated.outcome(), api::Outcome::AlreadySo, "{repeated:?}");
    assert_eq!(forwarded(&repeated), forwarded(&made), "one operation makes one forward");

    let open =
        |port| Asked::Open(api::OpenForward { pane: "server".into(), port, ..Default::default() });
    let opened = asked(&mut client, open(Some(port)));
    assert_eq!(opened.outcome(), api::Outcome::Done, "{opened:?}");
    let reached = forwarded(&opened).clone();
    assert_eq!(reached.url, reached.listen.as_ref().map(|listen| format!("http://{listen}/")));
    let no_port = asked(&mut client, open(Some(70_000)));
    assert_eq!(no_port.refusal(), api::Refusal::Invalid, "{no_port:?}");

    let list = |client: &mut Api| {
        let answer = asked(client, Asked::List(api::ListForwards { machine: "devenv".into() }));
        match answer.detail {
            Some(api::answer::Detail::Forwards(found)) => found.forwards,
            other => panic!("no forwards in {other:?}"),
        }
    };
    let rows = list(&mut client);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let of_pane = rows.iter().find(|row| Some(&row.id) == reached.id.as_ref()).expect("its row");
    assert_eq!(of_pane.pane.as_deref(), Some("server"));
    assert_eq!(of_pane.to, format!("127.0.0.1:{port}"));
    for row in rows {
        let remove = api::RemoveForward { id: row.id, ..api::RemoveForward::default() };
        let removed = asked(&mut client, Asked::Remove(remove));
        assert_eq!(removed.outcome(), api::Outcome::Done, "{removed:?}");
    }
    assert!(list(&mut client).is_empty());
}
