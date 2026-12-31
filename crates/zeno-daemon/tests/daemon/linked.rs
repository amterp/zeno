//! Two daemons linked the way a window links a laptop's daemon to a devenv's (MIP-4, section 11;
//! Fencil: messaging-across-machines).
//! Here both run on this machine: the near one is told the far one's socket, as the app tells
//! it the local end of the ssh forward, and cutting the link is hanging up the request that
//! holds it, as a window that quits does.

use std::collections::VecDeque;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use prost::Message;

use crate::handoff::HeldAtVersion;
use crate::plugins::saved_when;
use crate::pushed_plugins::configure_policies;
use crate::support::*;
use proto::msg_answer::{self, Answer};
use proto::msg_request::{self, Request as Asked};
use proto::request::Service;

pub(crate) const LINKING: Duration = zeno_harness::PATIENCE;

/// Holds each frame from the far daemon that matches, and every frame after it, until the next
/// of `releases` hears. With none left, frames pass.
pub(crate) struct HoldPeerFrame {
    pub(crate) matches: fn(&proto::peer_frame::Frame) -> bool,
    pub(crate) held: std::sync::mpsc::Sender<proto::peer_frame::Frame>,
    pub(crate) releases: std::sync::Mutex<VecDeque<std::sync::mpsc::Receiver<()>>>,
}

pub(crate) fn is_reply(
    frame: &proto::peer_frame::Frame,
    matches: fn(&proto::peer_reply::Reply) -> bool,
) -> bool {
    match frame {
        proto::peer_frame::Frame::Reply(reply) => reply.reply.as_ref().is_some_and(matches),
        _ => false,
    }
}

struct WatchPeerWho(std::sync::mpsc::Sender<()>);

impl zeno_harness::Pump for WatchPeerWho {
    fn carry(&self, mut client: std::os::unix::net::UnixStream, daemon: &std::path::Path) {
        use std::net::Shutdown;

        use proto::connection::{receive, send};
        use proto::peer_frame::Frame;

        let mut upstream = std::os::unix::net::UnixStream::connect(daemon).unwrap();
        let mut reading = upstream.try_clone().unwrap();
        let mut sending = client.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut reading, &mut sending);
            let _ = sending.shutdown(Shutdown::Both);
        });
        let hello = receive::<proto::Hello>(&mut client).unwrap().unwrap();
        send(&mut upstream, &hello).unwrap();
        while let Ok(Some(frame)) = receive::<proto::PeerFrame>(&mut client) {
            if matches!(
                frame.frame,
                Some(Frame::Call(proto::PeerCall {
                    call: Some(proto::peer_call::Call::Who(_)),
                    ..
                }))
            ) {
                let _ = self.0.send(());
            }
            if send(&mut upstream, &frame).is_err() {
                break;
            }
        }
        let _ = upstream.shutdown(Shutdown::Both);
    }
}

struct OldPostOutcomes;

/// Cuts the link in place of carrying a post over it, and carries nothing more: the daemon that
/// dialed dials again, and would post over this link rather than a new one.
#[derive(Default)]
struct CutAtPost {
    cut: std::sync::atomic::AtomicBool,
}

impl zeno_harness::Pump for CutAtPost {
    fn carry(&self, mut client: std::os::unix::net::UnixStream, daemon: &std::path::Path) {
        use std::net::Shutdown;
        use std::sync::atomic::Ordering;

        use proto::connection::{receive, send};
        use proto::peer_call::Call;
        use proto::peer_frame::Frame;

        if self.cut.load(Ordering::SeqCst) {
            return;
        }
        let mut upstream = std::os::unix::net::UnixStream::connect(daemon).unwrap();
        let mut reading = upstream.try_clone().unwrap();
        let mut sending = client.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut reading, &mut sending);
            let _ = sending.shutdown(Shutdown::Both);
        });
        let hello = receive::<proto::Hello>(&mut client).unwrap().unwrap();
        send(&mut upstream, &hello).unwrap();
        while let Ok(Some(frame)) = receive::<proto::PeerFrame>(&mut client) {
            let posts = matches!(
                frame.frame,
                Some(Frame::Call(proto::PeerCall { call: Some(Call::Post(_)), .. }))
            );
            if posts || send(&mut upstream, &frame).is_err() {
                break;
            }
        }
        self.cut.store(true, Ordering::SeqCst);
        let _ = upstream.shutdown(Shutdown::Both);
        let _ = client.shutdown(Shutdown::Both);
    }
}

struct OverlapReplication;

impl zeno_harness::Pump for OverlapReplication {
    fn carry(&self, mut client: std::os::unix::net::UnixStream, daemon: &std::path::Path) {
        use std::net::Shutdown;

        use proto::connection::{receive, send};
        use proto::msg_answer::entry::What;
        use proto::peer_call::Call;
        use proto::peer_frame::Frame;

        let mut upstream = std::os::unix::net::UnixStream::connect(daemon).unwrap();
        let mut reading = upstream.try_clone().unwrap();
        let mut sending = client.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut reading, &mut sending);
            let _ = sending.shutdown(Shutdown::Both);
        });
        let hello = receive::<proto::Hello>(&mut client).unwrap().unwrap();
        send(&mut upstream, &hello).unwrap();

        let mut last = None;
        while let Ok(Some(mut frame)) = receive::<proto::PeerFrame>(&mut client) {
            if let Some(Frame::Call(proto::PeerCall {
                call: Some(Call::Replicate(caught)), ..
            })) = &mut frame.frame
                && let [entry] = caught.entries.as_slice()
                && matches!(entry.what, Some(What::Post(_)))
                && let Some(earlier) = last.replace(entry.clone())
                && earlier.number + 1 == entry.number
            {
                // A concurrent refetch can produce this overlap when its answer is applied
                // after another batch has applied the first entry.
                caught.entries.insert(0, earlier);
            }
            if send(&mut upstream, &frame).is_err() {
                break;
            }
        }
        let _ = upstream.shutdown(Shutdown::Both);
        let _ = client.shutdown(Shutdown::Both);
    }
}

impl zeno_harness::Pump for OldPostOutcomes {
    fn carry(&self, mut client: std::os::unix::net::UnixStream, daemon: &std::path::Path) {
        use std::net::Shutdown;

        use proto::connection::{receive, send};
        use proto::peer_reply::Reply;

        let mut upstream = std::os::unix::net::UnixStream::connect(daemon).unwrap();
        let mut reading = client.try_clone().unwrap();
        let mut sending = upstream.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut reading, &mut sending);
            let _ = sending.shutdown(Shutdown::Both);
        });
        let mut hello = receive::<proto::HelloAnswer>(&mut upstream).unwrap().unwrap();
        let Some(proto::hello_answer::Answer::Welcome(welcome)) = hello.answer.as_mut() else {
            panic!("the real daemon should accept the peer: {hello:?}");
        };
        welcome.protocol.as_mut().unwrap().minor = 18;
        send(&mut client, &hello).unwrap();

        while let Ok(Some(mut frame)) = receive::<proto::PeerFrame>(&mut upstream) {
            if let Some(proto::peer_frame::Frame::Reply(reply)) = &mut frame.frame {
                let reached = match &mut reply.reply {
                    Some(Reply::Posted(posted)) => posted.reached.as_mut_slice(),
                    Some(Reply::Applied(applied)) => applied.reached.as_mut_slice(),
                    _ => &mut [],
                };
                for recipient in reached {
                    recipient.outcome_known = false;
                }
            }
            if send(&mut client, &frame).is_err() {
                break;
            }
        }
        let _ = client.shutdown(Shutdown::Both);
        let _ = upstream.shutdown(Shutdown::Both);
    }
}

impl zeno_harness::Pump for HoldPeerFrame {
    fn carry(&self, client: std::os::unix::net::UnixStream, daemon: &std::path::Path) {
        let mut upstream = std::os::unix::net::UnixStream::connect(daemon).unwrap();
        let mut reading = client.try_clone().unwrap();
        let mut sending = upstream.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut reading, &mut sending);
            let _ = sending.shutdown(std::net::Shutdown::Both);
        });
        let mut client = client;
        let mut welcomed = false;
        while let Ok(Some(frame)) =
            zeno_frame::read_frame_or_end(&mut upstream, proto::connection::LARGEST_MESSAGE)
        {
            if welcomed
                && let Some(held) = proto::PeerFrame::decode(frame.as_slice())
                    .ok()
                    .and_then(|frame| frame.frame)
                    .filter(self.matches)
            {
                let release = self.releases.lock().unwrap().pop_front();
                if let Some(release) = release {
                    let _ = self.held.send(held);
                    if release.recv_timeout(LINKING).is_err() {
                        break;
                    }
                }
            }
            welcomed = true;
            if zeno_frame::write_frame(&mut client, &frame).is_err() {
                break;
            }
        }
        let _ = client.shutdown(std::net::Shutdown::Both);
        let _ = upstream.shutdown(std::net::Shutdown::Both);
    }
}

fn next_answer(control: &mut Control, id: u64) -> proto::Answer {
    let Some(proto::control_message::Message::Answer(answer)) = control.next_message(LINKING)
    else {
        panic!("request {id} was not answered while the carried reply was held")
    };
    assert_eq!(answer.id, id, "the later request must finish before the carried one");
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    answer
}

#[test]
fn a_held_carried_reply_does_not_hold_up_later_requests_on_the_connection() {
    let (near, far) = (daemon(), daemon());
    let (held, waiting) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(HoldPeerFrame {
            matches: |frame| {
                is_reply(frame, |reply| matches!(reply, proto::peer_reply::Reply::Carried(_)))
            },
            held,
            releases: std::sync::Mutex::new([released].into()),
        }),
    );
    let mut logging = following(&near);
    let mut holding = near.connect();
    holding.send(msg(
        &named("app"),
        Asked::Peer(msg_request::Peer {
            name: "far".to_string(),
            socket: relay.socket_path().display().to_string(),
        }),
    ));
    assert!(
        logging
            .logged_until("msg.peer.linked", LINKING)
            .iter()
            .any(|line| { line.line.contains("msg.peer.linked") })
    );
    let (mut control, mut remote) = (near.connect(), far.connect());
    let person = msg_request::Caller::default();
    join(&mut remote, &named("critic"), "critic", "review");
    join(&mut control, &person, "@human", "review");
    expect(
        &mut control,
        msg(
            &named("builder"),
            Asked::GroupNew(msg_request::GroupNew {
                group: "local".to_string(),
                policy: None,
                paused: false,
                ..Default::default()
            }),
        ),
        proto::Outcome::Done,
    );
    let carried = control.send(msg(
        &person,
        Asked::GroupDelete(msg_request::GroupDelete { group: "review@far".to_string() }),
    ));
    waiting.recv_timeout(LINKING).expect("the real peer reply is held by the relay");
    let snapshot = control.send(snapshot_request());
    let joined = control.send(msg(
        &named("observer"),
        Asked::Join(msg_request::Join {
            name: Some("observer".to_string()),
            group: Some("local".to_string()),
        }),
    ));
    let posted = control.send(post(&named("observer"), Some("local"), &[], "still responsive"));
    for id in [snapshot, joined, posted] {
        next_answer(&mut control, id);
    }
    release.send(()).unwrap();
    let answer = next_answer(&mut control, carried);
    let Some(proto::answer::Detail::Msg(answer)) = answer.detail else { panic!("a msg answer") };
    let Some(Answer::Deleted(deleted)) = answer.answer else { panic!("a deletion") };
    assert_eq!(deleted.group, "review@far");
    let mut members = deleted.let_go;
    members.sort();
    assert_eq!(members, ["@human", "critic@far"]);
}

#[test]
fn ending_the_control_reader_cancels_a_carried_wait_while_the_client_stays_open() {
    let (near, far) = (daemon(), daemon());
    let mut logging = following(&near);
    let _holding = link(&near, &far, &mut logging, 1);
    let person = msg_request::Caller::default();
    join(&mut near.connect(), &person, "@human", "review");
    let (mut client, _) = proto::connection::connect(
        far.socket_path(),
        proto::ConnectionKind::Control,
        "a client that sends a malformed frame",
    )
    .unwrap();
    client.set_read_timeout(Some(LINKING)).unwrap();
    proto::connection::send(
        &mut client,
        &proto::Request {
            id: 41,
            service: Some(msg(&person, Asked::Wait(msg_request::Wait::default()))),
        },
    )
    .unwrap();
    assert!(
        logging
            .logged_until("msg.waiting", LINKING)
            .iter()
            .any(|line| { line.line.contains("msg.waiting") })
    );
    proto::connection::send(
        &mut client,
        &proto::Request { id: 42, service: Some(snapshot_request()) },
    )
    .unwrap();
    let next: Option<proto::ControlMessage> = proto::connection::receive(&mut client)
        .expect("the later snapshot must be answered while the carried wait is pending");
    let Some(proto::ControlMessage {
        message: Some(proto::control_message::Message::Answer(answer)),
    }) = next
    else {
        panic!("the snapshot must finish while the carried wait is pending")
    };
    assert_eq!(answer.id, 42);
    assert_eq!(answer.outcome(), proto::Outcome::Done);
    let mut malformed = Vec::new();
    zeno_frame::write_frame(&mut malformed, &[0x0f]).unwrap();
    let following = proto::Request { id: 43, service: Some(snapshot_request()) }.encode_to_vec();
    zeno_frame::write_frame(&mut malformed, &following).unwrap();
    std::io::Write::write_all(&mut client, &malformed).unwrap();
    assert!(
        logging
            .logged_until("msg.wait.ended", LINKING)
            .iter()
            .any(|line| { line.line.contains("msg.wait.ended") }),
        "ending the reader must cancel the wait without the client closing its socket"
    );
    // The daemon hangs up with request 43 unread, which Linux reports to the client as a reset
    // and macOS as the end of the stream.
    let mut after = [0u8; 1];
    match std::io::Read::read(&mut client, &mut after) {
        Ok(0) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("the daemon must hang up without answering request 43: read {other:?}"),
    }
}

/// A Claude session's wake socket, which keeps its participant alive while it is bound.
struct WakeSocket {
    path: PathBuf,
    _listener: UnixListener,
}

impl WakeSocket {
    fn bind(daemon: &Daemon, name: &str) -> WakeSocket {
        let path = daemon.root().join(format!("{name}.wake_socket.sock"));
        let listener = UnixListener::bind(&path).expect("the scratch root takes a socket");
        WakeSocket { path, _listener: listener }
    }

    fn caller(&self) -> msg_request::Caller {
        let inode = std::fs::metadata(&self.path).expect("the socket exists").ino();
        msg_request::Caller {
            wake_socket: Some(msg_request::Inbox {
                socket: self.path.display().to_string(),
                inode,
                harness: "claude".to_string(),
                variable: String::new(),
                wake: String::new(),
            }),
            ..msg_request::Caller::default()
        }
    }
}

pub(crate) fn named(name: &str) -> msg_request::Caller {
    msg_request::Caller { as_name: Some(name.to_string()), ..msg_request::Caller::default() }
}

pub(crate) fn msg(caller: &msg_request::Caller, asked: Asked) -> Service {
    Service::Msg(proto::MsgRequest { caller: Some(caller.clone()), request: Some(asked) })
}

pub(crate) fn msg_answer(asked: &zeno_harness::Asked) -> &proto::MsgAnswer {
    match &asked.answer.detail {
        Some(proto::answer::Detail::Msg(answer)) => answer,
        other => panic!("a msg request answered with {other:?}: {}", asked.answer.reason),
    }
}

/// Joins `group` as `name`, returning the group as the daemon names it.
pub(crate) fn join(
    control: &mut Control,
    caller: &msg_request::Caller,
    name: &str,
    group: &str,
) -> String {
    let asked = Asked::Join(msg_request::Join {
        name: Some(name.to_string()),
        group: Some(group.to_string()),
    });
    let joined = expect(control, msg(caller, asked), proto::Outcome::Done);
    match &msg_answer(&joined).answer {
        Some(Answer::Joined(joined)) => joined.group.clone().unwrap_or_default(),
        other => panic!("a join answered with {other:?}"),
    }
}

pub(crate) fn post(
    caller: &msg_request::Caller,
    group: Option<&str>,
    to: &[&str],
    body: &str,
) -> Service {
    let asked = Asked::Post(msg_request::Post {
        group: group.map(str::to_string),
        to: to.iter().map(|name| (*name).to_string()).collect(),
        body: body.to_string(),
        ..Default::default()
    });
    msg(caller, asked)
}

fn reached(asked: &zeno_harness::Asked) -> Vec<(String, msg_answer::Reach)> {
    match &msg_answer(asked).answer {
        Some(Answer::Posted(posted)) => {
            posted.reached.iter().map(|reached| (reached.name.clone(), reached.reach())).collect()
        }
        other => panic!("a post answered with {other:?}"),
    }
}

/// The messages a caller's reads return once any have arrived, for a post made by another
/// daemon: that daemon logs its post before the reader's daemon holds it.
fn read_once_some_arrive(control: &mut Control, caller: &msg_request::Caller) -> Vec<String> {
    let mut messages = Vec::new();
    until(
        "a post from the linked daemon to arrive",
        || {
            messages.extend(read(control, caller).0);
            !messages.is_empty()
        },
        || "every read came back empty".to_string(),
    );
    messages
}

/// The messages a read or log returned, as `group author: body`, and the machine each group
/// may be behind.
pub(crate) fn read(
    control: &mut Control,
    caller: &msg_request::Caller,
) -> (Vec<String>, Vec<String>) {
    let asked = expect(
        control,
        msg(caller, Asked::Read(msg_request::Read { group: None, ..Default::default() })),
        proto::Outcome::Done,
    );
    let Some(Answer::Entries(entries)) = &msg_answer(&asked).answer else {
        panic!("expected entries, got {:?}", msg_answer(&asked));
    };
    let mut messages = Vec::new();
    for group in &entries.groups {
        for entry in &group.entries {
            if let Some(msg_answer::entry::What::Post(message)) = &entry.what {
                messages.push(format!("{} {}: {}", group.group, message.author, message.body));
            }
        }
    }
    let behind = entries.groups.iter().filter_map(|group| group.behind.clone()).collect();
    (messages, behind)
}

fn who(control: &mut Control, group: &str) -> Vec<(String, msg_answer::Liveness)> {
    let asked = Asked::Who(msg_request::Who { group: Some(group.to_string()) });
    let answered = expect(control, msg(&named("reader"), asked), proto::Outcome::Done);
    let Some(Answer::Members(members)) = &msg_answer(&answered).answer else {
        panic!("expected members, got {:?}", msg_answer(&answered));
    };
    members.members.iter().map(|member| (member.name.clone(), member.liveness())).collect()
}

/// Tells `near` that the machine it calls `far` has its daemon at `far`'s socket, and returns
/// the connection holding that, once the link is up.
pub(crate) fn link(near: &Daemon, far: &Daemon, logging: &mut Control, times: usize) -> Control {
    link_at(near, far.socket_path(), logging, times)
}

pub(crate) fn link_at(
    near: &Daemon,
    socket: &std::path::Path,
    logging: &mut Control,
    times: usize,
) -> Control {
    link_named(near, socket, "far", logging, times)
}

/// Tells `near` that the machine it calls `name` has its daemon at `socket`, and returns the
/// connection holding that once `logging` has seen `times` links come up.
pub(crate) fn link_named(
    near: &Daemon,
    socket: &std::path::Path,
    name: &str,
    logging: &mut Control,
    times: usize,
) -> Control {
    let mut holding = near.connect();
    let peer = msg_request::Peer { name: name.to_string(), socket: socket.display().to_string() };
    holding.send(msg(&named("app"), Asked::Peer(peer)));
    wait_for_links(logging, times);
    holding
}

pub(crate) fn wait_for_links(logging: &mut Control, times: usize) {
    let linked = logging.logged_times_until("msg.peer.linked", times, LINKING);
    let count = linked.iter().filter(|line| line.line.contains("msg.peer.linked")).count();
    assert_eq!(count, times, "expected this daemon's links to come up within {LINKING:?}");
}

#[test]
fn joining_a_remote_group_with_as_leaves_the_callers_pane_bound() {
    let (near, far) = (Daemon::start_detecting(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut near_control, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    join(&mut near_control, &in_pane("p1"), "builder", "desk");
    join(&mut far_control, &named("lead"), "lead", "review");
    let _holding = link(&near, &far, &mut following(&near), 1);

    let named = msg_request::Caller { as_name: Some("temporary".into()), ..in_pane("p1") };
    let request = Asked::Join(msg_request::Join { group: Some("review@far".into()), name: None });
    let joined = expect(&mut near_control, msg(&named, request), proto::Outcome::Done);
    assert_eq!(msg_answer(&joined).caller, "temporary");

    let read = Asked::Read(msg_request::Read::default());
    let read = expect(&mut near_control, msg(&in_pane("p1"), read), proto::Outcome::Done);
    assert_eq!(msg_answer(&read).caller, "builder");
}

#[test]
fn post_outcomes_distinguish_a_new_peer_an_old_peer_and_a_cut_link() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");
    join(&mut far_control, &named("critic"), "critic", "review");
    join(&mut far_control, &named("critic"), "critic", "desk");
    assert_eq!(join(&mut near_control, &named("builder"), "builder", "desk"), "desk@far");
    let mut client = near.api();
    let mut post_to_critic = |operation: &str, group: &str| {
        let asked = client.ask(crate::support::post(api::NewPost {
            operation: operation.into(),
            group: group.into(),
            to: vec!["critic@far".into()],
            r#as: "builder".into(),
            body: "review this".into(),
            ..Default::default()
        }));
        assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
        let [recipient] = asked.posted().recipient_outcomes.as_slice() else {
            panic!("expected one recipient: {:?}", asked.posted());
        };
        assert_eq!(recipient.recipient, "critic@far");
        recipient.disposition()
    };
    assert_eq!(post_to_critic("current", "review"), api::PostDisposition::Waiting);
    assert_eq!(post_to_critic("current-home", "desk@far"), api::PostDisposition::Waiting);

    cut(holding, &mut near_log, &mut far_log, 1);
    assert_eq!(post_to_critic("cut", "review"), api::PostDisposition::Unreachable);

    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(OldPostOutcomes),
    );
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 2);
    assert_eq!(post_to_critic("old-replica", "review"), api::PostDisposition::Unknown);
    assert_eq!(post_to_critic("old-home", "desk@far"), api::PostDisposition::Unknown);

    let asked = expect(
        &mut near_control,
        post(&named("builder"), Some("review"), &["critic"], "same CLI reach"),
        proto::Outcome::Done,
    );
    assert_eq!(reached(&asked), [("critic@far".to_string(), msg_answer::Reach::Waiting)]);
}

#[test]
fn an_older_link_joins_with_the_home_daemons_lua_group_policy() {
    let files: &[(&str, &str)] = &[
        ("plugin.toml", "name = \"conversation\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        (
            "init.lua",
            r#"zeno.group_defaults{
                named = { review = { delivery = "when_idle", may_override = {"critic@far"} } },
            }"#,
        ),
    ];
    let near =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("conversation", files)]);
    let far = daemon();
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(OldPostOutcomes),
    );
    let _holding = link_at(&near, relay.socket_path(), &mut following(&near), 1);
    let (builder, critic) = (named("builder"), named("critic"));
    let mut home = near.connect();
    expect(
        &mut home,
        session(proto::session_request::Request::ListPlugins(
            proto::session_request::ListPlugins {},
        )),
        proto::Outcome::Done,
    );
    join(&mut home, &builder, "builder", "review");
    let mut replica = far.connect();
    let joined = expect(
        &mut replica,
        msg(
            &critic,
            Asked::Join(msg_request::Join {
                name: Some("critic".into()),
                group: Some("review".into()),
            }),
        ),
        proto::Outcome::Done,
    );
    let Some(Answer::Joined(joined)) = &msg_answer(&joined).answer else { panic!("{joined:?}") };
    let name = joined.group.clone().unwrap();
    assert!(joined.groups.contains(&name));
    let peer = name.strip_prefix("review@").expect("review is kept on the other machine");
    let groups = expect(
        &mut replica,
        msg(&critic, Asked::Groups(msg_request::Groups {})),
        proto::Outcome::Done,
    );
    let Some(Answer::Groups(groups)) = &msg_answer(&groups).answer else { panic!("{groups:?}") };
    let group = groups.groups.iter().find(|group| group.group == name).unwrap();
    assert_eq!(group.members, [format!("builder@{peer}"), "critic".to_string()]);
    let policy = group.policy.as_ref().unwrap();
    assert_eq!(policy.delivery(), proto::Delivery::WhenIdle);
    assert_eq!(policy.may_override.as_ref().unwrap().names, ["critic"]);
    let log = expect(
        &mut replica,
        msg(&critic, Asked::Log(msg_request::Log { group: name, ..Default::default() })),
        proto::Outcome::Done,
    );
    let Some(Answer::Entries(log)) = &msg_answer(&log).answer else { panic!("{log:?}") };
    let created = &log.groups[0].entries[0];
    assert!(matches!(created.what, Some(msg_answer::entry::What::Made(_))));
    assert!(created.initial_policy.is_none());
}

#[test]
fn overlapping_replication_returns_one_outcome_for_the_new_post() {
    let (near, far) = (daemon(), daemon());
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(OverlapReplication),
    );
    let _holding = link_at(&near, relay.socket_path(), &mut following(&near), 1);
    join(&mut near.connect(), &named("builder"), "builder", "review");
    join(&mut far.connect(), &named("critic"), "critic", "review");
    let mut far_log = following(&far);
    let mut waiting = far.connect();
    waiting.send(msg(&named("critic"), Asked::Wait(msg_request::Wait::default())));
    far_log.logged_until("msg.waiting", LINKING);

    let mut client = near.api();
    for (operation, disposition) in
        [("first", api::PostDisposition::Woken), ("next", api::PostDisposition::Waiting)]
    {
        let answered = client.ask(crate::support::post(api::NewPost {
            operation: operation.into(),
            group: "review".into(),
            to: vec!["critic@far".into()],
            r#as: "builder".into(),
            body: "review this".into(),
            ..Default::default()
        }));
        assert_eq!(answered.outcome(), api::Outcome::Done, "{:?}", answered.answer);
        let outcomes = &answered.posted().recipient_outcomes;
        assert_eq!(outcomes.len(), 1, "{operation}: {outcomes:?}");
        assert_eq!(outcomes[0].recipient, "critic@far");
        assert_eq!(outcomes[0].disposition(), disposition);
    }
}

/// The callsign the daemon `control` is connected to drew for `pane`.
fn callsign(control: &mut Control, pane: &str) -> String {
    snapshot(control)
        .panes
        .into_iter()
        .find(|record| record.pane == pane)
        .and_then(|record| record.callsign)
        .unwrap_or_else(|| panic!("{pane} was drawn a callsign"))
}

/// The lines `daemon`'s fake agents were rung with.
fn rung(daemon: &Daemon) -> Vec<String> {
    let heard = std::fs::read_to_string(daemon.root().join("home/fake-agent-heard"));
    let heard = heard.unwrap_or_default();
    heard.lines().filter(|line| line.starts_with("[zeno] ")).map(str::to_string).collect()
}

/// Hangs up the request holding the link, and waits for both daemons to say it is down.
pub(crate) fn cut(holding: Control, near_log: &mut Control, far_log: &mut Control, times: usize) {
    drop(holding);
    for log in [near_log, far_log] {
        let lines = log.logged_times_until("msg.peer.unlinked", times, LINKING);
        let count = lines.iter().filter(|line| line.line.contains("msg.peer.unlinked")).count();
        assert_eq!(count, times, "each daemon saw the link go down");
    }
}

/// A member on the far daemon joins a group made on the near one by its name alone, is woken
/// from a wait by a post there, and the guard holds its own post until it has read.
#[test]
fn members_on_two_linked_daemons_share_a_group_and_the_guard_holds_across() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);

    assert_eq!(join(&mut near_control, &named("builder"), "builder", "review"), "review");
    let there = join(&mut far_control, &named("critic"), "critic", "review");
    assert!(there.starts_with("review@"), "the far daemon holds the near one's review: {there}");

    let mut far_log = following(&far);
    let mut waiting = far.connect();
    waiting.send(msg(&named("critic"), Asked::Wait(msg_request::Wait::default())));
    far_log.logged_until("msg.waiting", LINKING);
    let posted = expect(
        &mut near_control,
        post(&named("builder"), None, &[], "rebase first"),
        proto::Outcome::Done,
    );
    assert_eq!(reached(&posted), [("critic@far".to_string(), msg_answer::Reach::Woken)]);
    let woken = match waiting.next_message(LINKING) {
        Some(proto::control_message::Message::Answer(answer)) => answer,
        other => panic!("the far wait was answered: {other:?}"),
    };
    let Some(proto::answer::Detail::Msg(proto::MsgAnswer {
        answer: Some(Answer::Notices(notices)),
        ..
    })) = woken.detail
    else {
        panic!("a wait answered with notices: {woken:?}");
    };
    assert_eq!(notices.notices[0].group, there);

    let refused = far_control.ask(post(&named("critic"), None, &[], "pushed"));
    assert_eq!(msg_answer(&refused).refusal, "unread", "{}", refused.answer.reason);
    let (messages, _) = read(&mut far_control, &named("critic"));
    let host = there.trim_start_matches("review@");
    assert_eq!(messages, [format!("{there} builder@{host}: rebase first")]);
    expect(&mut far_control, post(&named("critic"), None, &[], "rebased"), proto::Outcome::Done);
    let (messages, _) = read(&mut near_control, &named("builder"));
    assert_eq!(messages, ["review critic@far: rebased"]);
}

/// `who` on either daemon names every member of the group, the other machine's with that
/// machine's name, and says so when that machine cannot be asked.
#[test]
fn who_names_the_members_on_both_machines() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    let critic = WakeSocket::bind(&far, "critic");
    join(&mut near_control, &named("builder"), "builder", "review");
    join(&mut far_control, &critic.caller(), "critic", "review");

    let members = who(&mut near_control, "review");
    let critic_there = members.iter().find(|(name, _)| name == "critic@far");
    assert_eq!(critic_there.map(|(_, liveness)| *liveness), Some(msg_answer::Liveness::Alive));

    cut(holding, &mut near_log, &mut far_log, 1);
    let members = who(&mut near_control, "review");
    let critic_there = members.iter().find(|(name, _)| name == "critic@far");
    assert_eq!(
        critic_there.map(|(_, liveness)| *liveness),
        Some(msg_answer::Liveness::Unreachable)
    );
}

/// While the link is down a post to a group kept on the other machine is refused at once,
/// naming it; a group kept here posts as ever; and what the near daemon's group took meanwhile
/// reaches the far member once the link is back.
#[test]
fn a_cut_link_refuses_posts_across_at_once_and_local_groups_still_post() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");
    let there = join(&mut far_control, &named("critic"), "critic", "review");
    join(&mut far_control, &named("critic"), "critic", "desk");
    join(&mut far_control, &named("scout"), "scout", "desk");

    cut(holding, &mut near_log, &mut far_log, 1);
    let started = Instant::now();
    let refused = far_control.ask(post(&named("critic"), Some("review"), &[], "anyone?"));
    assert!(started.elapsed() < Duration::from_secs(2), "refused at once: {:?}", started.elapsed());
    assert_eq!(msg_answer(&refused).refusal, "unreachable", "{}", refused.answer.reason);
    let host = there.trim_start_matches("review@");
    assert!(refused.answer.reason.contains(host), "names the machine: {}", refused.answer.reason);

    let desk = expect(
        &mut far_control,
        post(&named("critic"), Some("desk"), &[], "still here"),
        proto::Outcome::Done,
    );
    assert_eq!(reached(&desk), [("scout".to_string(), msg_answer::Reach::Waiting)]);
    let kept = expect(
        &mut near_control,
        post(&named("builder"), None, &["critic"], "while you were away"),
        proto::Outcome::Done,
    );
    assert_eq!(reached(&kept), [("critic@far".to_string(), msg_answer::Reach::Unreachable)]);
    let (_, behind) = read(&mut far_control, &named("critic"));
    assert_eq!(behind, [host.to_string()], "the replica may be behind while the link is down");

    let _holding = link(&near, &far, &mut near_log, 2);
    let caught_up = read_once_some_arrive(&mut far_control, &named("critic"));
    assert_eq!(caught_up, [format!("{there} builder@{host}: while you were away")]);
}

/// A follow of a replica's log answers when the link to the group's home goes down, with no
/// entries and the machine it may be behind, so whoever shows the log can say so while nothing
/// arrives. The link coming back is said the same way.
#[test]
fn a_follow_of_a_replica_says_when_its_home_goes_and_comes_back() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");
    let there = join(&mut far_control, &named("critic"), "critic", "review");
    let host = there.trim_start_matches("review@").to_string();
    // `since` is past every entry the replica holds, so only the link moving answers it. Waits
    // until the daemon is following, by the `since` its log gives.
    let follow = |far_log: &mut Control, since: u64| {
        let log = msg_request::Log {
            group: there.clone(),
            since,
            follow: true,
            ..msg_request::Log::default()
        };
        let mut waiting = far.connect();
        let caller = named("critic");
        let (tell, answered) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let answered = waiting.ask(msg(&caller, Asked::Log(log)));
            let Some(proto::answer::Detail::Msg(answer)) = answered.answer.detail else {
                panic!("a follow answered with {:?}", answered.answer.reason);
            };
            let Some(Answer::Entries(entries)) = answer.answer else {
                panic!("a follow answered with {answer:?}");
            };
            let group = entries.groups.into_iter().next().expect("the followed group");
            let _ = tell.send((group.entries.len(), group.behind));
        });
        let began = |line: &str| {
            line.contains("msg.following") && line.contains(&format!(r#""since":"{since}""#))
        };
        far_log.logged_matching_until(began, LINKING);
        answered
    };
    let answer = |waiting: std::sync::mpsc::Receiver<(usize, Option<String>)>| {
        waiting
            .recv_timeout(LINKING)
            .unwrap_or_else(|_| panic!("the follow did not answer within {LINKING:?}"))
    };

    let waiting = follow(&mut far_log, 1_000);
    cut(holding, &mut near_log, &mut far_log, 1);
    assert_eq!(
        answer(waiting),
        (0, Some(host.clone())),
        "answered with no entries, saying it is behind"
    );

    let waiting = follow(&mut far_log, 2_000);
    let _holding = link(&near, &far, &mut near_log, 2);
    assert_eq!(answer(waiting), (0, None), "answered once the link is back");
}

/// A link whose far end has stopped answering without closing - a laptop asleep, its ssh
/// connection to the devenv stalled rather than dropped - refuses a change to a group kept there
/// as unanswered once its patience runs out, rather than at once as a cut link does: the change
/// may have landed.
#[test]
fn a_link_to_a_machine_that_stopped_answering_refuses_as_unanswered() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");
    join(&mut far_control, &named("critic"), "critic", "review");

    let signal = |signal: &str| {
        let pid = near.pid().to_string();
        let sent = std::process::Command::new("kill").args([signal, &pid]).status();
        assert!(sent.is_ok_and(|status| status.success()), "kill {signal} {pid}");
    };
    signal("-STOP");
    let started = Instant::now();
    let leave = Asked::Leave(msg_request::Leave { group: Some("review".to_string()) });
    let refused = far_control.ask(msg(&named("critic"), leave));
    let waited = started.elapsed();
    signal("-CONT");
    assert_eq!(msg_answer(&refused).refusal, "unanswered", "{}", refused.answer.reason);
    assert!(
        (Duration::from_secs(4)..Duration::from_secs(15)).contains(&waited),
        "refused once a call's patience ran out, not at once: {waited:?}"
    );
}

/// A daemon that restarts or hands over holds a group kept on another machine from its first
/// answer: empty, and saying it may be behind, until the link returns and the refetch brings
/// what was posted meanwhile. Replicas are not kept, and before this the group did not exist
/// until the relink.
fn a_replica_is_held_across(start_again: fn(&mut Daemon)) {
    let (near, mut far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");
    let there = join(&mut far_control, &named("critic"), "critic", "review");
    let host = there.trim_start_matches("review@").to_string();
    expect(&mut near_control, post(&named("builder"), None, &[], "before"), proto::Outcome::Done);
    assert_eq!(read(&mut far_control, &named("critic")).0.len(), 1);
    cut(holding, &mut near_log, &mut far_log, 1);
    drop((far_control, far_log));

    start_again(&mut far);
    let mut far_control = far.connect();
    expect(
        &mut near_control,
        post(&named("builder"), None, &[], "meanwhile"),
        proto::Outcome::Done,
    );
    let (messages, behind) = read(&mut far_control, &named("critic"));
    assert!(messages.is_empty(), "nothing is there before the relink: {messages:?}");
    assert_eq!(behind, [host.as_str()], "the group is held, and may be behind");

    let _holding = link(&near, &far, &mut near_log, 2);
    let caught_up = read_once_some_arrive(&mut far_control, &named("critic"));
    assert_eq!(caught_up, [format!("{there} builder@{host}: meanwhile")]);
}

#[test]
fn a_replica_is_held_across_a_restart_and_catches_up_on_relink() {
    a_replica_is_held_across(|daemon| {
        daemon.kill();
        daemon.restart();
    });
}

#[test]
fn a_replica_is_held_across_a_handoff_and_catches_up_on_relink() {
    a_replica_is_held_across(|daemon| {
        let answer = daemon.replace(None);
        assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    });
}

/// Replicas are not kept, so the link fetches a group's whole log again after a takeover. The
/// members' places are kept, and neither a post one of them had read nor that they read it is told
/// as new.
#[test]
fn a_takeover_tells_the_plugins_only_the_posts_nobody_here_had_read() {
    const MANIFEST: &str = "name = \"hearing\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";
    const INIT: &str = r#"
local heard, read = {}, {}
zeno.on("msg.posted", { scope = "all" }, function(ev)
  heard[#heard + 1] = ev.entry.post.body
  zeno.store:set("heard", heard)
  zeno.store:set(ev.entry.post.body, ev.entry.number)
end)
zeno.on("msg.read", { scope = "all" }, function(ev)
  if ev.member == "critic" then read[#read + 1] = ev.place end
  zeno.store:set("read", read)
end)
"#;
    let hearing: &[(&str, &str)] = &[("plugin.toml", MANIFEST), ("init.lua", INIT)];
    let near = daemon();
    let mut far =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("hearing", hearing)]);
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");
    join(&mut far_control, &named("critic"), "critic", "review");
    let mut say = |body: &str| {
        expect(&mut near_control, post(&named("builder"), None, &[], body), proto::Outcome::Done);
    };
    let heard = |daemon: &Daemon, last: &str| {
        let saved = saved_when(daemon, "hearing", "the plugin to hear the last post", |saved| {
            let heard = saved["global"]["heard"].as_array();
            heard.and_then(|heard| heard.last()).is_some_and(|post| post == last)
        });
        saved["global"].clone()
    };
    for body in ["first", "second", "third"] {
        say(body);
        read_once_some_arrive(&mut far_control, &named("critic"));
    }
    assert_eq!(heard(&far, "third")["heard"], serde_json::json!(["first", "second", "third"]));
    cut(holding, &mut near_log, &mut far_log, 1);
    drop((far_control, far_log));

    let answer = far.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    say("meanwhile");
    join(&mut far.connect(), &named("scout"), "scout", "elsewhere");
    let _holding = link(&near, &far, &mut near_log, 2);
    read_once_some_arrive(&mut far.connect(), &named("critic"));
    say("afterward");

    let saved = heard(&far, "afterward");
    assert_eq!(saved["heard"], serde_json::json!(["meanwhile", "afterward"]));
    let read: Vec<u64> = serde_json::from_value(saved["read"].clone()).unwrap();
    let third = saved["third"].as_u64().unwrap();
    assert!(read.iter().all(|place| *place > third), "read before the takeover: {read:?}");
}

/// A link stays up while a daemon asks the program that would replace it for its version.
#[test]
fn a_linked_daemons_post_is_taken_while_a_handoff_waits_for_the_version() {
    let held = HeldAtVersion::new("linked", 1);
    let (near, mut far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let _holding = link(&near, &far, &mut following(&near), 1);
    join(&mut far_control, &named("critic"), "critic", "desk");
    assert_eq!(join(&mut near_control, &named("builder"), "builder", "desk"), "desk@far");

    let replacing = far.start_replacing(Some(&held.program));
    held.until_asked();
    let posted = post(&named("builder"), Some("desk@far"), &["critic"], "parsed");
    expect(&mut near_control, posted, proto::Outcome::Done);
    held.let_go();
    far.finish_replacing(replacing);

    assert_eq!(read(&mut far_control, &named("critic")).0.len(), 1);
}

/// A handoff that fails before it refuses messages leaves the links up, so this daemon must not
/// start its messages over as if they had dropped.
#[test]
fn a_replica_is_whole_after_a_handoff_the_new_daemon_refuses() {
    let mut near = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "refuse")]);
    let far = daemon();
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let _holding = link(&near, &far, &mut following(&near), 1);
    join(&mut far_control, &named("critic"), "critic", "desk");
    assert_eq!(join(&mut near_control, &named("builder"), "builder", "desk"), "desk@far");
    let posted = post(&named("critic"), Some("desk"), &[], "parsed");
    expect(&mut far_control, posted, proto::Outcome::Done);

    let answer = near.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);

    let (messages, behind) = read(&mut near_control, &named("builder"));
    assert_eq!(messages, ["desk@far critic@far: parsed"]);
    assert!(behind.is_empty(), "{behind:?}");
}

#[test]
fn a_replica_keeps_an_old_posts_immediate_delivery_at_work() {
    let (mut near, far) = (daemon(), Daemon::start_detecting());
    let (mut home, mut remote) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    make(&mut remote, create("worker", in_new_tab("t")));
    far.run_agent("worker");
    let worker = msg_request::Caller { pane: Some("worker".into()), ..Default::default() };
    let builder = named("builder");
    join(&mut home, &builder, "builder", "review");
    let replica = join(&mut remote, &worker, "worker", "review");
    far.set_agent_state("worker", proto::AgentState::Working);
    cut(holding, &mut near_log, &mut far_log, 1);
    expect(&mut home, post(&builder, None, &[], "while away"), proto::Outcome::Done);
    near.kill();

    let log = near.socket_path().with_extension("msg").join("groups/review.log");
    let contents = std::fs::read_to_string(&log).unwrap();
    let mut lines: Vec<_> = contents.lines().map(str::to_string).collect();
    let last = lines.last_mut().expect("the group kept its post");
    let mut entry: serde_json::Value = serde_json::from_str(last).unwrap();
    let old_post = entry.as_object_mut().unwrap();
    assert_eq!(old_post["body"], "while away");
    old_post.remove("delivery");
    old_post.remove("override");
    old_post.insert("urgent".into(), true.into());
    *last = serde_json::to_string(&entry).unwrap();
    std::fs::write(log, lines.join("\n") + "\n").unwrap();
    near.restart();

    let _holding = link(&near, &far, &mut following(&near), 1);
    let post = until_some("the old post to reach the at-work hook", || {
        let asked = Asked::Read(msg_request::Read {
            group: Some(replica.clone()),
            hook: msg_request::read::Hook::AtWork.into(),
            ..Default::default()
        });
        let read = expect(&mut remote, msg(&worker, asked), proto::Outcome::Done);
        let Some(Answer::Entries(entries)) = &msg_answer(&read).answer else { panic!("{read:?}") };
        entries.groups.iter().flat_map(|group| &group.entries).find_map(|entry| match &entry.what {
            Some(msg_answer::entry::What::Post(post)) if post.body == "while away" => {
                Some(post.clone())
            }
            _ => None,
        })
    });
    assert_eq!((post.delivery, post.r#override), (None, None));
}

/// Whatever dials a daemon as a peer is held to the names an honest one sends: it cannot join or
/// leave as one of this machine's own participants, and a replicate it sends for a group this
/// machine keeps, or for a name no group could have, is refused and changes nothing here.
#[test]
fn a_peer_acting_as_this_machines_own_is_refused() {
    use proto::peer_frame::Frame;
    use proto::{peer_call, peer_reply};
    let near = daemon();
    let mut near_control = near.connect();
    join(&mut near_control, &named("builder"), "builder", "review");
    let before = read(&mut near_control, &named("builder"));

    let (mut peer, _) = proto::connection::connect(
        near.socket_path(),
        proto::ConnectionKind::Peer,
        "a test posing as another machine",
    )
    .expect("the daemon takes a peer");
    let introduce = proto::Introduce {
        name: "far".to_string(),
        you: "here".to_string(),
        human_here: Some(true),
        home_claim_id: None,
        home_attended: false,
        overlay_features: Vec::new(),
    };
    let frame = |frame| proto::PeerFrame { frame: Some(frame) };
    proto::connection::send(&mut peer, &frame(Frame::Introduce(introduce))).unwrap();
    let _: Option<proto::PeerFrame> = proto::connection::receive(&mut peer).unwrap();

    let caught = |group: &str| proto::Caught {
        group: group.to_string(),
        entries: Vec::new(),
        policy: Some(msg_request::Policy {
            membership: vec!["*".to_string()],
            ..msg_request::Policy::default()
        }),
        more: false,
        paused: false,
        legacy_immediate_posts: Vec::new(),
    };
    let calls = [
        peer_call::Call::Join(peer_call::Join {
            name: "builder@here".to_string(),
            group: "review".to_string(),
            head: 0,
            was: None,
        }),
        peer_call::Call::Leave(peer_call::Leave {
            name: "builder@here".to_string(),
            group: "review".to_string(),
            head: 0,
        }),
        peer_call::Call::Replicate(caught("review@here")),
        peer_call::Call::Replicate(caught("x'; sh; '")),
    ];
    for (id, call) in (1..).zip(calls) {
        let asked = proto::PeerCall { id, call: Some(call.clone()), ..Default::default() };
        proto::connection::send(&mut peer, &frame(Frame::Call(asked))).unwrap();
        let reply = loop {
            match proto::connection::receive::<proto::PeerFrame>(&mut peer).unwrap() {
                Some(proto::PeerFrame { frame: Some(Frame::Reply(reply)) }) => break reply,
                Some(_) => {}
                None => panic!("the daemon hung up on {call:?}"),
            }
        };
        let Some(peer_reply::Reply::Refused(refused)) = reply.reply else {
            panic!("{call:?} was answered {:?}", reply.reply);
        };
        assert_eq!(refused.code, "bad_name", "{call:?}: {}", refused.words);
    }
    assert_eq!(read(&mut near_control, &named("builder")), before, "nothing changed here");
    let log = expect(
        &mut near_control,
        msg(
            &named("builder"),
            Asked::Log(msg_request::Log { group: "review".to_string(), ..Default::default() }),
        ),
        proto::Outcome::Done,
    );
    let Some(Answer::Entries(entries)) = &msg_answer(&log).answer else { panic!("a log") };
    let whats: Vec<_> = entries.groups[0].entries.iter().map(|entry| entry.what.clone()).collect();
    assert!(
        whats.iter().all(|what| !matches!(what, Some(msg_answer::entry::What::Left(_)))),
        "builder is still in review: {whats:?}"
    );
}

/// The human is homed on the machine the app runs on (MIP-4, section 10; Fencil:
/// messaging-human-participant-and-home), which is the one whose
/// daemon dials the link. The daemon it dials has no human of its own: a person's shell there
/// is the near machine's human, whose cursors and notices are kept on the near daemon, and an
/// agent there that asks for the human reaches the near one, which alone tells its windows.
#[test]
fn a_daemon_dialed_from_the_apps_machine_has_no_human_of_its_own() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let mut near_log = following(&near);
    // This machine previously hosted the app. With the app closed, accept the new home.
    expect(
        &mut far_control,
        session(
            proto::session_request::Request::SetMachineLinks(proto::SetMachineLinks::default()),
        ),
        proto::Outcome::Done,
    );
    let mut far_app = far.connect();
    expect(&mut far_app, attending_request(), proto::Outcome::Done);
    expect(
        &mut far_app,
        session(
            proto::session_request::Request::SetMachineLinks(proto::SetMachineLinks::default()),
        ),
        proto::Outcome::Done,
    );
    let _holding = link(&near, &far, &mut near_log, 1);
    drop(far_app);
    until(
        "the far app to close",
        || snapshot(&mut far_control).presence.is_some_and(|presence| !presence.attended),
        || "the link is still up".to_string(),
    );
    let person = msg_request::Caller::default();

    join(&mut far_control, &named("critic"), "critic", "review");
    assert_eq!(join(&mut near_control, &person, "@human", "review"), "review@far");

    let posted = expect(
        &mut far_control,
        post(&named("critic"), None, &[], "the lexer is done"),
        proto::Outcome::Done,
    );
    let woke = reached(&posted);
    assert_eq!(woke.len(), 1, "one human, on the near machine: {woke:?}");
    assert!(woke[0].0.starts_with("@human@"), "{woke:?}");
    assert!(snapshot(&mut far_control).human.is_empty(), "the far daemon told of a human");
    let told = snapshot(&mut near_control).human;
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!((told[0].group.as_str(), told[0].count), ("review@far", 1));

    join(&mut far_control, &named("scout"), "scout", "other");
    let posted = expect(
        &mut far_control,
        post(&named("scout"), None, &["@human"], "a question"),
        proto::Outcome::Done,
    );
    let woke = reached(&posted);
    assert!(woke.len() == 1 && woke[0].0.starts_with("@human@"), "{woke:?}");
    let told = snapshot(&mut near_control).human;
    assert!(told.iter().any(|told| told.group == "@human+scout@far"), "{told:?}");
}

#[test]
fn an_older_group_home_cannot_accept_a_post_that_needs_pane_attribution() {
    let near = Daemon::start_detecting_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.19")]);
    let far = daemon();
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut near_control, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    let _holding = link(&near, &far, &mut following(&near), 1);
    join(&mut far_control, &named("critic"), "critic", "review");
    let person = msg_request::Caller::default();
    let group = join(&mut near_control, &person, "@human", "review");
    let agent = msg_request::Caller { as_name: Some("@human".into()), ..in_pane("p1") };
    let refused = expect(
        &mut near_control,
        post(&agent, Some(&group), &[], "from the pane"),
        proto::Outcome::Refused,
    );
    assert_eq!(msg_answer(&refused).refusal, "attribution_unsupported");
    assert!(refused.answer.reason.contains("far"), "{:?}", refused.answer.reason);
    expect(
        &mut near_control,
        post(&person, Some(&group), &[], "from the person"),
        proto::Outcome::Done,
    );
    let (received, _) = read(&mut far_control, &named("critic"));
    assert_eq!(received.len(), 1, "{received:?}");
    assert!(received[0].starts_with("review @human@"), "{received:?}");
    assert!(received[0].ends_with(": from the person"), "{received:?}");
}

#[test]
fn an_older_human_home_cannot_accept_a_carried_post_that_needs_pane_attribution() {
    let near = daemon();
    let far = Daemon::start_detecting_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.19")]);
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    let _holding = link(&near, &far, &mut following(&near), 1);
    join(&mut near_control, &named("critic"), "critic", "review");
    let person = msg_request::Caller::default();
    join(&mut near_control, &person, "@human", "review");
    let agent = msg_request::Caller { as_name: Some("@human".into()), ..in_pane("p1") };
    let refused = expect(
        &mut far_control,
        post(&agent, None, &["critic"], "from the pane"),
        proto::Outcome::Refused,
    );
    assert_eq!(msg_answer(&refused).refusal, "attribution_unsupported");
    assert!(refused.answer.reason.contains("1.19"), "{:?}", refused.answer.reason);
    expect(
        &mut far_control,
        post(&person, Some("review"), &["critic"], "from the person"),
        proto::Outcome::Done,
    );
    assert_eq!(read(&mut near_control, &named("critic")).0, ["review @human: from the person"]);
}

#[test]
fn an_older_group_home_only_accepts_an_explicit_addressed_post() {
    let near = daemon_with(&[("ZENO_DAEMON_PEERS_SPEAK", "1.29")]);
    let far = daemon();
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let _holding = link(&near, &far, &mut following(&near), 1);
    join(&mut far_control, &named("reviewer"), "reviewer", "pair");
    let builder = named("builder");
    let group = join(&mut near_control, &builder, "builder", "pair");
    assert_eq!(group, "pair@far");

    let implicit = expect(
        &mut near_control,
        post(&builder, None, &["reviewer"], "implicit"),
        proto::Outcome::Refused,
    );
    assert_eq!(msg_answer(&implicit).refusal, "exact_post_members_unsupported");
    assert!(read(&mut far_control, &named("reviewer")).0.is_empty());

    expect(
        &mut near_control,
        post(&builder, Some(&group), &["reviewer"], "explicit"),
        proto::Outcome::Done,
    );
    let received = read(&mut far_control, &named("reviewer")).0;
    assert_eq!(received.len(), 1);
    assert!(
        received[0].starts_with("pair builder@") && received[0].ends_with(": explicit"),
        "{received:?}"
    );
}

/// A post `--to` a pane on the other machine, whose agent never joined anything and shares no
/// group with the author, rings that agent there: the near daemon asks the far one who the pane
/// is, and makes the group of the two.
#[test]
fn a_post_to_a_pane_on_the_linked_machine_rings_it_there() {
    let (near, far) = (daemon(), Daemon::start_detecting());
    let mut far_control = far.connect();
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    let mut near_control = near.connect();
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");

    let posted = expect(
        &mut near_control,
        post(&named("builder"), None, &["p1"], "carry on"),
        proto::Outcome::Done,
    );
    let reached = reached(&posted);
    assert_eq!(reached.len(), 1, "{reached:?}");
    assert_eq!(reached[0].0, "p1@far");
    let rung = until_some("the far agent to be rung", || rung(&far).into_iter().next());
    let mut pair = ["builder".to_string(), callsign(&mut far_control, "p1")];
    pair.sort();
    assert!(rung.contains(&format!("{}@", pair.join("+"))), "{rung}");

    let refused = near_control.ask(post(&named("builder"), None, &["nobody"], "anyone?"));
    assert_eq!(msg_answer(&refused).refusal, "no_such_participant", "{}", refused.answer.reason);
}

#[test]
fn a_qualified_remote_pane_id_stops_taking_posts_when_it_closes() {
    let (near, far) = (daemon(), Daemon::start_detecting());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    let builder = named("builder");
    join(&mut near_control, &builder, "builder", "review");
    expect(
        &mut far_control,
        msg(
            &in_pane("p1"),
            Asked::Join(msg_request::Join { name: None, group: Some("review".to_string()) }),
        ),
        proto::Outcome::Done,
    );
    expect(
        &mut far_control,
        post(&in_pane("p1"), Some("review"), &[], "review ready"),
        proto::Outcome::Done,
    );
    read(&mut near_control, &builder);
    expect(
        &mut near_control,
        post(&builder, Some("review"), &["p1@far"], "thanks"),
        proto::Outcome::Done,
    );
    expect(&mut far_control, close_request("p1"), proto::Outcome::Done);

    let late = post(&builder, Some("review"), &["p1@far"], "too late");
    let refused = expect(&mut near_control, late, proto::Outcome::Refused);
    assert_eq!(msg_answer(&refused).refusal, "no_such_participant");

    let log = Asked::Log(msg_request::Log { group: "review".to_string(), ..Default::default() });
    let history = expect(&mut near_control, msg(&builder, log), proto::Outcome::Done);
    assert_eq!(messages_of(&history), ["review p1@far: review ready", "review builder: thanks"]);
}

/// A post to a pane on the linked machine whose wake waits there says so, as it does for a pane
/// here: what the wake waits for, and what the agent is doing.
#[test]
fn a_post_to_a_linked_machines_pane_says_what_its_wake_waits_for() {
    let (near, far) = (daemon(), Daemon::start_detecting());
    let mut far_control = far.connect();
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    far.set_agent_state("p1", proto::AgentState::Blocked);
    let mut near_control = near.connect();
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");

    let posted = expect(
        &mut near_control,
        post(&named("builder"), None, &["p1"], "carry on"),
        proto::Outcome::Done,
    );
    let Some(Answer::Posted(posted)) = &msg_answer(&posted).answer else {
        panic!("a post answered with {:?}", msg_answer(&posted));
    };
    let reached = &posted.reached[0];
    assert_eq!(
        (reached.name.as_str(), reached.reach(), reached.until(), reached.activity()),
        (
            "p1@far",
            msg_answer::Reach::Deferred,
            // Posted to reach it at once, it waits only for the dialog to close.
            msg_answer::Until::Unblocked,
            msg_answer::Activity::Blocked
        ),
    );
}

/// A wake held at a linked machine's agent says what holds it, as it does for an agent here.
#[test]
fn a_post_to_a_linked_machines_pane_says_why_its_wake_is_held() {
    let (near, far) = (daemon(), Daemon::start_detecting());
    let mut far_control = far.connect();
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    far.type_into("p1", "menu");
    until_text(&mut far_control, "p1", "PROBE-MENU");
    // The quiet the doorbell waits for after input, `QUIET`: until then the wake waits for that
    // and not for the menu.
    std::thread::sleep(Duration::from_secs(3));
    let mut near_control = near.connect();
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");

    let posted = expect(
        &mut near_control,
        post(&named("builder"), None, &["p1"], "carry on"),
        proto::Outcome::Done,
    );
    let Some(Answer::Posted(posted)) = &msg_answer(&posted).answer else {
        panic!("a post answered with {:?}", msg_answer(&posted));
    };
    let reached = &posted.reached[0];
    assert_eq!(
        (reached.reach(), reached.until()),
        (msg_answer::Reach::Deferred, msg_answer::Until::Prompt)
    );
    assert_eq!(reached.held.as_deref(), Some("a menu opened from its prompt covers its prompt"));
}

/// A post to the name a pane on the linked machine went by before it was renamed is refused
/// saying what it is called now there, as it is for a pane here, rather than as nobody.
#[test]
fn a_name_a_linked_machines_pane_went_by_before_a_rename_says_what_it_is_called_now() {
    let (near, far) = (daemon(), Daemon::start_detecting());
    let mut far_control = far.connect();
    let ledger = proto::pane_request::Create {
        name: Some("ledger".to_string()),
        ..create("p2", in_new_tab("t2"))
    };
    make(&mut far_control, ledger);
    far.run_agent("p2");
    let rename =
        proto::pane_request::Rename { pane: "p2".to_string(), name: Some("draft".to_string()) };
    let rename = pane(proto::pane_request::Request::Rename(rename));
    expect(&mut far_control, rename, proto::Outcome::Done);
    let mut near_control = near.connect();
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");

    let refused = near_control.ask(post(&named("builder"), None, &["ledger"], "still there?"));
    assert_eq!(msg_answer(&refused).refusal, "renamed", "{}", refused.answer.reason);
    let reason = &refused.answer.reason;
    assert!(reason.contains("draft") && reason.contains("p2@far"), "{reason}");
}

/// A name a pane goes by here and one goes by on the linked machine means neither, as it means
/// neither to `zeno pane send`: the near daemon asks the far one before it settles on its own.
#[test]
fn a_name_panes_go_by_on_both_linked_machines_is_refused_naming_each() {
    let (near, far) = (daemon(), Daemon::start_detecting());
    let clerk = |pane: &str, tab: &str| proto::pane_request::Create {
        name: Some("clerk".to_string()),
        ..create(pane, in_new_tab(tab))
    };
    let mut far_control = far.connect();
    make(&mut far_control, clerk("p2", "t2"));
    far.run_agent("p2");
    let mut near_control = near.connect();
    make(&mut near_control, clerk("p1", "t1"));
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");

    let refused = near_control.ask(post(&named("builder"), None, &["clerk"], "which?"));
    assert_eq!(msg_answer(&refused).refusal, "which_participant", "{}", refused.answer.reason);
    assert!(refused.answer.reason.contains("p1 or p2@far"), "{}", refused.answer.reason);
    let posted = expect(
        &mut near_control,
        post(&named("builder"), None, &["clerk@far"], "carry on"),
        proto::Outcome::Done,
    );
    assert_eq!(reached(&posted)[0].0, "p2@far");
}

/// A name a pane goes by on the linked machine and a participant in another pane there joined
/// by means both: the far daemon names each by its pane's id rather than answering with the
/// pane, and the near one refuses the post naming both, either of which reaches its agent.
#[test]
fn a_name_a_pane_and_a_participant_go_by_on_the_linked_machine_is_refused_naming_each() {
    let (near, far) = (daemon(), Daemon::start_detecting());
    let mut far_control = far.connect();
    make(&mut far_control, create("p3", in_new_tab("t3")));
    far.run_agent("p3");
    join(&mut far_control, &in_pane("p3"), "review", "council");
    let review = proto::pane_request::Create {
        name: Some("review".to_string()),
        ..create("p2", in_new_tab("t2"))
    };
    make(&mut far_control, review);
    far.run_agent("p2");
    let mut near_control = near.connect();
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "crew");

    let refused = near_control.ask(post(&named("builder"), None, &["review"], "which?"));
    assert_eq!(msg_answer(&refused).refusal, "which_participant", "{}", refused.answer.reason);
    assert!(refused.answer.reason.contains("p2@far or p3@far"), "{}", refused.answer.reason);
    let posted = expect(
        &mut near_control,
        post(&named("builder"), None, &["p3@far"], "you"),
        proto::Outcome::Done,
    );
    assert_eq!(reached(&posted)[0].0, "review@far");
}

/// An agent in a pane on the other machine is shown by its pane's callsign with the machine,
/// as one here is by its callsign: in the group made for the two, beside its id in an answer,
/// and in the `from` of what wakes the agent here, whichever machine keeps the group.
#[test]
fn a_pane_on_the_linked_machine_is_shown_by_its_callsign() {
    let (near, far) = (Daemon::start_detecting(), Daemon::start_detecting());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut near_control, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    make(&mut far_control, create("p2", in_new_tab("t2")));
    far.run_agent("p2");
    let (heron, otter) = (callsign(&mut near_control, "p1"), callsign(&mut far_control, "p2"));
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);

    let to = format!("{otter}@far");
    let posted =
        expect(&mut near_control, post(&in_pane("p1"), None, &[&to], "over"), proto::Outcome::Done);
    let Some(Answer::Posted(answer)) = &msg_answer(&posted).answer else { panic!("{posted:?}") };
    let mut pair = [heron.clone(), otter.clone()];
    pair.sort();
    assert_eq!(answer.group, pair.join("+"), "named by both callsigns");
    assert_eq!(reached(&posted)[0].0, "p2@far", "still known by its id");
    assert_eq!(msg_answer(&posted).called.get("p2@far"), Some(&to));
    let there = until_some("the far agent to be rung", || rung(&far).into_iter().next());
    assert!(there.contains(&format!(", from {heron}@")), "{there}");

    let (read_there, _) = read(&mut far_control, &in_pane("p2"));
    let group = read_there[0].split_whitespace().next().expect("a group").to_string();
    expect(&mut far_control, post(&in_pane("p2"), Some(&group), &[], "back"), proto::Outcome::Done);
    let here = until_some("the near agent to be rung", || rung(&near).into_iter().next());
    assert!(here.contains(&format!(", from {otter}@far.")), "{here}");
    let asked = Asked::Who(msg_request::Who { group: Some(answer.group.clone()) });
    let members = expect(&mut near_control, msg(&in_pane("p1"), asked), proto::Outcome::Done);
    assert_eq!(msg_answer(&members).called.get("p2@far"), Some(&to));
}

fn messages_of(asked: &zeno_harness::Asked) -> Vec<String> {
    let Some(Answer::Entries(entries)) = &msg_answer(asked).answer else {
        panic!("expected entries, got {:?}", msg_answer(asked));
    };
    let mut messages = Vec::new();
    for group in &entries.groups {
        for entry in &group.entries {
            if let Some(msg_answer::entry::What::Post(message)) = &entry.what {
                messages.push(format!("{} {}: {}", group.group, message.author, message.body));
            }
        }
    }
    messages
}

/// The person at a shell on the dialed machine is the near machine's human, and what the far
/// daemon cannot do as the human it carries to the near one, which does it and answers in its
/// own names: a post to a pane there, joining, reading, waiting and making a group. A wait
/// whose caller hangs up ends on the near daemon too. With the link cut, the far daemon says
/// there is no link to carry it over.
#[test]
fn the_persons_requests_on_the_dialed_machine_are_carried_to_the_near_one() {
    let near = daemon();
    let hold = near.root().join("hold-far-peer-registration");
    std::fs::write(&hold, "").unwrap();
    let far = Daemon::start_detecting_with(&[(
        "ZENO_DAEMON_PEER_REGISTRATION_HOLD",
        hold.to_str().unwrap(),
    )]);
    let mut far_control = far.connect();
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    std::fs::remove_file(&hold).unwrap();
    wait_for_links(&mut far_log, 1);
    let person = msg_request::Caller::default();

    let posted =
        expect(&mut far_control, post(&person, None, &["p1"], "carry on"), proto::Outcome::Done);
    let Some(Answer::Posted(answer)) = &msg_answer(&posted).answer else { panic!("{posted:?}") };
    let p1_callsign = callsign(&mut far_control, "p1");
    assert_eq!(
        answer.group,
        format!("@human+{p1_callsign}"),
        "made where the human's messages are kept"
    );
    let called = &msg_answer(&posted).called;
    assert_eq!(
        called.get("p1@far"),
        Some(&format!("{p1_callsign}@far")),
        "in the near machine's names"
    );
    let heard = far.root().join("home/fake-agent-heard");
    until_some("the far agent to be rung", || {
        let heard = std::fs::read_to_string(&heard).unwrap_or_default();
        heard.lines().any(|line| line.starts_with("[zeno] ")).then_some(())
    });

    join(&mut far_control, &named("critic"), "critic", "review");
    assert_eq!(join(&mut far_control, &person, "@human", "review"), "review@far");
    expect(
        &mut far_control,
        post(&named("critic"), None, &["@human"], "a question"),
        proto::Outcome::Done,
    );
    let read = expect(
        &mut far_control,
        msg(&person, Asked::Read(msg_request::Read { group: None, ..Default::default() })),
        proto::Outcome::Done,
    );
    assert_eq!(messages_of(&read), ["review@far critic@far: a question"]);

    let mut waiting = far.connect();
    waiting.send(msg(&person, Asked::Wait(msg_request::Wait::default())));
    near_log.logged_until("msg.waiting", LINKING);
    expect(
        &mut far_control,
        post(&named("critic"), None, &["@human"], "another"),
        proto::Outcome::Done,
    );
    match waiting.next_message(LINKING) {
        Some(proto::control_message::Message::Answer(answer)) => {
            assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
        }
        other => panic!("the carried wait was answered: {other:?}"),
    }
    expect(
        &mut far_control,
        msg(&person, Asked::Read(msg_request::Read { group: None, ..Default::default() })),
        proto::Outcome::Done,
    );
    let mut hanging_up = far.connect();
    hanging_up.send(msg(&person, Asked::Wait(msg_request::Wait::default())));
    near_log.logged_times_until("msg.waiting", 2, LINKING);
    drop(hanging_up);
    near_log.logged_until("msg.wait.ended", LINKING);

    let asked = Asked::GroupNew(msg_request::GroupNew {
        group: "board".to_string(),
        policy: None,
        paused: false,
        ..Default::default()
    });
    let made = expect(&mut far_control, msg(&person, asked), proto::Outcome::Done);
    let Some(Answer::Changed(changed)) = &msg_answer(&made).answer else { panic!("{made:?}") };
    assert_eq!(changed.group, "board");
    let asked = Asked::Pause(msg_request::Pause { group: "board".to_string() });
    let paused = expect(&mut far_control, msg(&person, asked), proto::Outcome::Done);
    let Some(Answer::Changed(changed)) = &msg_answer(&paused).answer else { panic!("{paused:?}") };
    assert_eq!(changed.group, "board", "a group the far machine holds nothing of");

    cut(holding, &mut near_log, &mut far_log, 1);
    let refused = far_control
        .ask(msg(&person, Asked::Read(msg_request::Read { group: None, ..Default::default() })));
    assert_eq!(msg_answer(&refused).refusal, "human_elsewhere", "{}", refused.answer.reason);
    assert!(refused.answer.reason.contains("no link"), "{}", refused.answer.reason);
}

#[test]
fn a_plugin_post_to_the_person_waits_for_its_home_link_to_register() {
    let near = daemon();
    let hold = near.root().join("hold-far-peer-registration");
    let mut far = Daemon::start_detecting_with(&[(
        "ZENO_DAEMON_PEER_REGISTRATION_HOLD",
        hold.to_str().unwrap(),
    )]);
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    wait_for_links(&mut far_log, 1);
    cut(holding, &mut near_log, &mut far_log, 1);
    far.kill();
    far.restart();

    std::fs::write(&hold, "").unwrap();
    let _holding = link(&near, &far, &mut near_log, 2);
    let mut control = far.connect();
    let mut logging = following(&far);
    let init = r#"
zeno.on("msg.posted", function(ev)
  if ev.entry.post.body ~= "trigger" then return end
  local intent = zeno.post{
    to = "@human", operation = "at-link-start", body = "from the linked plugin",
    give_up_after = "30s",
  }
  zeno.log.info("submitted", { outcome = intent.outcome or "pending" })
end)
"#;
    crate::pushed_plugins::pushed(
        &mut control,
        vec![crate::pushed_plugins::init_lua(init)],
        &serde_json::Value::Null,
    );
    let trigger = named("trigger");
    join(&mut control, &trigger, "trigger", "test");
    join(&mut control, &named("reader"), "reader", "test");
    expect(&mut control, post(&trigger, Some("test"), &[], "trigger"), proto::Outcome::Done);
    let submitted = r#""event":"plugin.user.submitted""#;
    let lines = logging.logged_until(submitted, LINKING);
    let answer = &lines.iter().find(|line| line.line.contains(submitted)).unwrap().line;
    assert!(answer.contains(r#""outcome":"pending""#), "{answer}");

    std::fs::remove_file(&hold).unwrap();
    let done = |line: &str| {
        line.contains(r#""event":"verb.ended""#) && line.contains(r#""operation":"at-link-start""#)
    };
    let lines = logging.logged_matching_until(done, LINKING);
    let ending = &lines.iter().find(|line| done(&line.line)).unwrap().line;
    assert!(ending.contains(r#""outcome":"done""#), "{ending}");
    let person = msg_request::Caller::default();
    let (posted, _) = read(&mut near.connect(), &person);
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(posted[0].ends_with(": from the linked plugin"), "{posted:?}");
}

/// The human on the app's machine pauses, resumes and deletes a group kept on the dialed one,
/// as from the sidebar: the near daemon refuses each as kept elsewhere and carries it there,
/// where it is done as the human, and the answer comes back in the near machine's names. A
/// deleted group is no longer listed for the human, and the human is refused once the link is
/// cut.
#[test]
fn the_humans_changes_to_a_group_kept_on_the_dialed_machine_are_carried_there() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    let person = msg_request::Caller::default();
    join(&mut far_control, &named("critic"), "critic", "review");
    join(&mut far_control, &named("critic"), "critic", "desk");
    assert_eq!(join(&mut near_control, &person, "@human", "review"), "review@far");
    assert_eq!(join(&mut near_control, &named("builder"), "builder", "desk"), "desk@far");

    let asked = Asked::Pause(msg_request::Pause { group: "review@far".to_string() });
    let paused = expect(&mut near_control, msg(&person, asked), proto::Outcome::Done);
    let Some(Answer::Changed(changed)) = &msg_answer(&paused).answer else { panic!("{paused:?}") };
    assert_eq!(changed.group, "review@far");
    let asked = Asked::Resume(msg_request::Resume { group: "review@far".to_string() });
    let resumed = expect(&mut near_control, msg(&person, asked), proto::Outcome::Done);
    let Some(Answer::Resumed(resumed)) = &msg_answer(&resumed).answer else {
        panic!("{resumed:?}")
    };
    assert_eq!(resumed.group, "review@far");

    let delete = |group: &str| Asked::GroupDelete(msg_request::GroupDelete { group: group.into() });
    let deleted =
        expect(&mut near_control, msg(&person, delete("review@far")), proto::Outcome::Done);
    let Some(Answer::Deleted(deleted)) = &msg_answer(&deleted).answer else {
        panic!("{deleted:?}")
    };
    assert_eq!(deleted.group, "review@far");
    let mut let_go = deleted.let_go.clone();
    let_go.sort();
    assert_eq!(let_go, ["@human", "critic@far"], "in the near machine's names");
    let groups = expect(
        &mut far_control,
        msg(&named("critic"), Asked::Groups(msg_request::Groups {})),
        proto::Outcome::Done,
    );
    let Some(Answer::Groups(groups)) = &msg_answer(&groups).answer else { panic!("{groups:?}") };
    let kept: Vec<&str> = groups.groups.iter().map(|group| group.group.as_str()).collect();
    assert_eq!(kept, ["desk"], "deleted where it was kept");
    until_some("the near machine to stop listing the group for the human", || {
        let listed = snapshot(&mut near_control).human;
        listed.iter().all(|notice| notice.group != "review@far").then_some(())
    });

    cut(holding, &mut near_log, &mut far_log, 1);
    let refused = near_control.ask(msg(&person, delete("desk@far")));
    assert_eq!(msg_answer(&refused).refusal, "kept_elsewhere", "{}", refused.answer.reason);
}

#[test]
fn group_policy_and_members_change_at_their_home_in_both_directions() {
    let (near, far) = (daemon(), daemon());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let _holding = link(&near, &far, &mut near_log, 1);
    wait_for_links(&mut far_log, 1);
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    join(&mut near_control, &named("near-owner"), "near-owner", "near-review");
    join(&mut far_control, &named("far-owner"), "far-owner", "far-review");
    let far_replica = join(&mut near_control, &named("near-agent"), "near-agent", "far-review");
    let near_replica = join(&mut far_control, &named("far-agent"), "far-agent", "near-review");
    let near_machine = near_replica.strip_prefix("near-review@").unwrap();
    assert_eq!(far_replica, "far-review@far");
    let person = msg_request::Caller::default();

    for home_is_far in [true, false] {
        let (
            home,
            source,
            home_group,
            home_owner,
            source_owner,
            source_agent,
            source_machine,
            home_machine,
        ) = if home_is_far {
            (
                &mut far_control,
                &mut near_control,
                "far-review",
                "far-owner",
                "near-owner",
                "near-agent",
                near_machine,
                "far",
            )
        } else {
            (
                &mut near_control,
                &mut far_control,
                "near-review",
                "near-owner",
                "far-owner",
                "far-agent",
                "far",
                near_machine,
            )
        };
        let source_group = format!("{home_group}@{home_machine}");
        let source_member = format!("{source_agent}@{source_machine}");
        let observer = format!("{home_owner}-observer");
        join(home, &named(&observer), &observer, &format!("{home_group}-other"));
        let set = || {
            Asked::GroupSet(msg_request::GroupSet {
                group: home_group.into(),
                policy: Some(carried_policy(home_owner, source_agent)),
                ..Default::default()
            })
        };
        let members = |add: &[&str], remove: &[&str]| {
            Asked::GroupMembers(msg_request::GroupMembers {
                group: source_group.clone(),
                add: add.iter().map(ToString::to_string).collect(),
                remove: remove.iter().map(ToString::to_string).collect(),
            })
        };
        let changed = changed_group(source, msg(&named(source_agent), set()));
        assert_eq!(changed.group, source_group);
        changed_group(source, msg(&person, set()));

        assert_carried_policy(home, home_group, home_owner, &source_member);

        // Neither new member is in this group. The home must ask the source about its owner.
        let add = members(&[source_owner], &[]);
        let added = changed_group(source, msg(&named(source_agent), add));
        let observer_here = format!("{observer}@{home_machine}");
        assert_eq!(added.added, [source_owner]);
        let added = changed_group(source, msg(&person, members(&[&observer], &[])));
        let observer_in_answer = if home_is_far { &observer_here } else { &observer };
        assert_eq!(added.added, [observer_in_answer.as_str()]);
        let refused = source.ask(msg(&named(source_owner), members(&[], &[&observer])));
        assert_eq!(msg_answer(&refused).refusal, "not_permitted");

        // The person can change the same group from either machine.
        let removed = changed_group(source, msg(&person, members(&[], &[&observer, source_owner])));
        let owner_in_answer = if home_is_far {
            source_owner.to_string()
        } else {
            format!("{source_owner}@{source_machine}")
        };
        assert_eq!(removed.removed, [observer_in_answer.as_str(), owner_in_answer.as_str()]);
        let members = who(home, home_group);
        assert_eq!(members.len(), 2, "{members:?}");
        assert!(members.iter().any(|(name, _)| name == home_owner));
        assert!(members.iter().any(|(name, _)| name == &source_member));
    }
}

fn changed_group(control: &mut Control, request: Service) -> msg_answer::Changed {
    let asked = expect(control, request, proto::Outcome::Done);
    let Some(Answer::Changed(changed)) = msg_answer(&asked).answer.clone() else {
        panic!("{asked:?}")
    };
    changed
}

fn carried_policy(home_owner: &str, source_agent: &str) -> msg_request::Policy {
    msg_request::Policy {
        membership: vec![home_owner.into(), source_agent.into(), "@human".into()],
        ring: [(
            "*".into(),
            msg_request::Names {
                names: vec![home_owner.into(), source_agent.into(), "@human".into()],
            },
        )]
        .into(),
        allow: [(source_agent.into(), msg_request::Names { names: vec![home_owner.into()] })]
            .into(),
        may_override: Some(msg_request::Names { names: vec![home_owner.into()] }),
        ..Default::default()
    }
}

fn assert_carried_policy(
    home: &mut Control,
    home_group: &str,
    home_owner: &str,
    source_member: &str,
) {
    let groups = expect(
        home,
        msg(&named(home_owner), Asked::Groups(msg_request::Groups {})),
        proto::Outcome::Done,
    );
    let Some(Answer::Groups(groups)) = &msg_answer(&groups).answer else { panic!("{groups:?}") };
    let policy = groups
        .groups
        .iter()
        .find(|group| group.group == home_group)
        .unwrap()
        .policy
        .as_ref()
        .unwrap();
    assert_eq!(policy.membership, [home_owner, source_member, "@human"]);
    assert_eq!(policy.ring["*"].names, [home_owner, source_member, "@human"]);
    assert_eq!(policy.allow[source_member].names, [home_owner]);
    assert_eq!(policy.may_override.as_ref().unwrap().names, [home_owner]);
}

/// An agent on the near machine pauses, resumes and deletes a group kept on the far one: each is
/// carried there and done as the agent as the far machine names it, under the group's policy
/// there, which can refuse it.
#[test]
fn an_agents_changes_to_a_group_kept_on_the_dialed_machine_are_carried_and_done_as_it() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    join(&mut far_control, &named("critic"), "critic", "desk");
    join(&mut far_control, &named("critic"), "critic", "closed");
    assert_eq!(join(&mut near_control, &named("builder"), "builder", "desk"), "desk@far");
    assert_eq!(join(&mut near_control, &named("builder"), "builder", "closed"), "closed@far");
    let mut far_log = following(&far);

    let asked = Asked::Pause(msg_request::Pause { group: "desk@far".to_string() });
    let paused = expect(&mut near_control, msg(&named("builder"), asked), proto::Outcome::Done);
    let Some(Answer::Changed(changed)) = &msg_answer(&paused).answer else { panic!("{paused:?}") };
    assert_eq!(changed.group, "desk@far", "in the near machine's names");
    far_log.logged_until(r#""agent":"builder""#, LINKING);
    let asked = Asked::Resume(msg_request::Resume { group: "desk@far".to_string() });
    let resumed = expect(&mut near_control, msg(&named("builder"), asked), proto::Outcome::Done);
    let Some(Answer::Resumed(resumed)) = &msg_answer(&resumed).answer else {
        panic!("{resumed:?}")
    };
    assert_eq!(resumed.group, "desk@far");

    let set = |group: &str, membership: &[&str]| {
        let policy = msg_request::Policy {
            ring: std::collections::HashMap::new(),
            allow: std::collections::HashMap::new(),
            membership: membership.iter().map(ToString::to_string).collect(),
            may_override: None,
            delivery: None,
        };
        Asked::GroupSet(msg_request::GroupSet {
            group: group.to_string(),
            policy: Some(policy),
            ..Default::default()
        })
    };
    let delete = |group: &str| Asked::GroupDelete(msg_request::GroupDelete { group: group.into() });
    expect(
        &mut far_control,
        msg(&named("critic"), set("closed", &["critic"])),
        proto::Outcome::Done,
    );
    let refused = near_control.ask(msg(&named("builder"), delete("closed@far")));
    assert_eq!(msg_answer(&refused).refusal, "not_permitted", "{}", refused.answer.reason);

    let deleted =
        expect(&mut near_control, msg(&named("builder"), delete("desk@far")), proto::Outcome::Done);
    let Some(Answer::Deleted(deleted)) = &msg_answer(&deleted).answer else {
        panic!("{deleted:?}")
    };
    assert_eq!(deleted.group, "desk@far");
    let groups = expect(
        &mut far_control,
        msg(&named("critic"), Asked::Groups(msg_request::Groups {})),
        proto::Outcome::Done,
    );
    let Some(Answer::Groups(groups)) = &msg_answer(&groups).answer else { panic!("{groups:?}") };
    let kept: Vec<&str> = groups.groups.iter().map(|group| group.group.as_str()).collect();
    assert_eq!(kept, ["closed"], "deleted where it was kept");
}

pub(crate) fn in_pane(pane: &str) -> msg_request::Caller {
    msg_request::Caller { pane: Some(pane.to_string()), ..msg_request::Caller::default() }
}

/// A helper on the far machine whose parent is a pane on the near one tells it there when it
/// blocks (MIP-7, section 4; Fencil: helper-notices-to-parent-and-escalation): the far daemon asks
/// the near one who the parent's pane is, as a
/// post `--to` it would. Its report to the parent counts, so going idle after it tells nobody.
#[test]
fn a_helper_tells_its_parent_on_the_linked_machine() {
    let near = Daemon::start_detecting();
    let far = Daemon::start_detecting();
    configure_policies(
        &far,
        serde_json::json!({"helpers": {"settle": "1s", "escalate_after": "3m"}}),
    );
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut near_control, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let _holding = link(&near, &far, &mut near_log, 1);

    make(&mut far_control, helper("p2", "p1", among_helpers("t1", "p1's helpers")));
    far.run_agent("p2");
    far.set_agent_state("p2", proto::AgentState::Working);
    far.set_agent_state("p2", proto::AgentState::Blocked);
    far_log.logged_until(r#""event":"plugin.helpers.told""#, LINKING);
    let told = read_once_some_arrive(&mut near_control, &in_pane("p1"));
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(" @zeno@") && told[0].contains(" is blocked at a dialog: "));

    read(&mut far_control, &in_pane("p2"));
    expect(
        &mut far_control,
        post(&in_pane("p2"), None, &["p1"], "my report"),
        proto::Outcome::Done,
    );
    far.set_agent_state("p2", proto::AgentState::Working);
    far.set_agent_state("p2", proto::AgentState::Idle);
    // Proving a negative: three times the second `settle` waits before telling.
    std::thread::sleep(Duration::from_secs(3));
    let (after, _) = read(&mut near_control, &in_pane("p1"));
    assert_eq!(after.len(), 1, "only the report: {after:?}");
    assert!(after[0].ends_with(": my report"), "{after:?}");
}

/// A helper's report to its parent counts though the group they share is kept on a machine whose
/// clock is an hour behind the helper's, which dates the report before the helper's work began:
/// the helper's own daemon notes that it posted. Going idle after it tells nobody, and going idle
/// without posting is told once.
#[test]
fn a_helper_an_hour_ahead_of_its_parents_clock_is_told_of_only_when_it_did_not_post() {
    let near = Daemon::start_detecting();
    let far = Daemon::start_held();
    far.advance(Duration::from_hours(1));
    configure_policies(
        &far,
        serde_json::json!({"helpers": {"settle": "1s", "escalate_after": "3m"}}),
    );
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut near_control, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let _holding = link(&near, &far, &mut near_log, 1);
    make(&mut far_control, helper("p2", "p1", among_helpers("t1", "p1's helpers")));
    far.run_agent("p2");
    let brief = post(&in_pane("p1"), None, &["p2"], "a brief");
    expect(&mut near_control, brief, proto::Outcome::Done);
    read(&mut far_control, &in_pane("p2"));

    let told = r#""event":"plugin.helpers.told""#;
    far.set_agent_state("p2", proto::AgentState::Working);
    let report = post(&in_pane("p2"), None, &["p1"], "my report");
    expect(&mut far_control, report, proto::Outcome::Done);
    far.set_agent_state("p2", proto::AgentState::Idle);
    // Proving a negative: three times `settle`, then a moment for a notice to reach the near one.
    let settled = far.advance(Duration::from_secs(3));
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(following(&far).count_logged(settled, &[told]), 0, "told of a helper that posted");
    let (after, _) = read(&mut near_control, &in_pane("p1"));
    assert_eq!(after.len(), 1, "only the report: {after:?}");
    assert!(after[0].ends_with(": my report"), "{after:?}");

    far.set_agent_state("p2", proto::AgentState::Working);
    far.set_agent_state("p2", proto::AgentState::Idle);
    far.advance(Duration::from_secs(1));
    far_log.logged_until(told, LINKING);
    let told = read_once_some_arrive(&mut near_control, &in_pane("p1"));
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(" went idle without posting "), "{told:?}");
}

/// A helper on the far machine whose parent on the near one has already posted to it tells the
/// parent in the group the two share, kept on the near machine, rather than in a second one kept
/// on the far: the parent's next post to it then needs no `--group`.
#[test]
fn a_helpers_notice_goes_in_the_group_it_shares_with_its_parent_on_the_linked_machine() {
    let near = Daemon::start_detecting();
    let far = Daemon::start_detecting();
    configure_policies(
        &far,
        serde_json::json!({"helpers": {"settle": "1s", "escalate_after": "3m"}}),
    );
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut near_control, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let _holding = link(&near, &far, &mut near_log, 1);
    make(&mut far_control, helper("p2", "p1", among_helpers("t1", "p1's helpers")));
    far.run_agent("p2");

    let brief = expect(
        &mut near_control,
        post(&in_pane("p1"), None, &["p2"], "a brief"),
        proto::Outcome::Done,
    );
    let Some(Answer::Posted(posted)) = &msg_answer(&brief).answer else { panic!("{brief:?}") };
    let pair = posted.group.clone();
    assert!(!pair.contains('@'), "kept on the near machine: {pair}");
    read(&mut far_control, &in_pane("p2"));

    far.set_agent_state("p2", proto::AgentState::Working);
    far.set_agent_state("p2", proto::AgentState::Blocked);
    far_log.logged_until(r#""event":"plugin.helpers.told""#, LINKING);
    let told = read_once_some_arrive(&mut near_control, &in_pane("p1"));
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with(&format!("{pair} @zeno: ")), "{told:?}");
    assert!(told[0].contains(" is blocked at a dialog: "), "{told:?}");

    expect(&mut near_control, post(&in_pane("p1"), None, &["p2"], "on it"), proto::Outcome::Done);
}

/// [`Daemon::run_agent`] in place of the pane's shell, for a test that needs no shell after it. One
/// the shell forks can stop with SIGTTIN at its first read, before macOS has it in the foreground.
fn exec_agent(daemon: &Daemon, pane: &str) {
    until_text(&mut daemon.connect(), pane, "$");
    daemon.type_into(pane, &format!("exec {}", daemon.agent_path().display()));
    daemon.until_agent_started(pane, proto::AgentState::Idle);
}

#[test]
fn a_helper_handoff_retries_a_notice_whose_home_saved_it_but_did_not_answer() {
    let mut near = Daemon::start_detecting();
    configure_policies(
        &near,
        serde_json::json!({"helpers": {"settle": "1s", "escalate_after": "3m"}}),
    );
    let far = Daemon::start_detecting();
    let (held, waiting) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(HoldPeerFrame {
            matches: |frame| {
                is_reply(frame, |reply| matches!(reply, proto::peer_reply::Reply::Posted(_)))
            },
            held,
            releases: std::sync::Mutex::new([released].into()),
        }),
    );
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
    make(&mut far_control, create("p1", in_new_tab("t1")));
    exec_agent(&far, "p1");
    make(&mut near_control, helper("p2", "p1", among_helpers("t1", "p1's helpers")));
    exec_agent(&near, "p2");
    expect(&mut far_control, post(&in_pane("p1"), None, &["p2"], "a brief"), proto::Outcome::Done);
    read(&mut near_control, &in_pane("p2"));
    near.set_agent_state("p2", proto::AgentState::Blocked);
    waiting.recv_timeout(LINKING).expect("the group home's answer was withheld");
    let (first, _) = read(&mut far_control, &in_pane("p1"));
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].contains("is blocked at a dialog"), "{first:?}");

    drop(release);
    cut(holding, &mut near_log, &mut far_log, 1);
    let replaced = near.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);
    let mut successor_log = following(&near);
    let _holding = link(&near, &far, &mut successor_log, 1);
    successor_log.logged_until(r#""event":"plugin.helpers.told""#, LINKING);
    let (again, _) = read(&mut far_control, &in_pane("p1"));
    assert!(again.is_empty(), "the retry must not append a second notice: {again:?}");
}

#[test]
fn a_helper_checks_its_remote_parent_only_when_a_notice_is_due() {
    let near = Daemon::start_detecting();
    configure_policies(
        &near,
        serde_json::json!({"helpers": {"settle": "1s", "escalate_after": "3m"}}),
    );
    let far = Daemon::start_detecting();
    let (asked, calls) = std::sync::mpsc::channel();
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(WatchPeerWho(asked)),
    );
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    join(&mut far_control, &in_pane("p1"), "parent", "pair");
    let mut logging = following(&near);
    let _holding = link_at(&near, relay.socket_path(), &mut logging, 1);
    make(&mut near_control, helper("p2", "p1", among_helpers("t1", "p1's helpers")));
    near.run_agent("p2");
    join(&mut near_control, &in_pane("p2"), "helper", "pair@far");
    assert_eq!(
        calls.recv_timeout(Duration::from_secs(6)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        "an idle helper with nothing to report must not poll its parent"
    );

    near.set_agent_state("p2", proto::AgentState::Blocked);
    calls.recv_timeout(LINKING).expect("the notice checked whether the parent was busy");
    logging.logged_until(r#""event":"plugin.helpers.told""#, LINKING);
}

#[test]
fn a_helpers_first_notice_respects_its_remote_parents_reach_guard() {
    let init = r#"
zeno.on("msg.posted", function(ev)
  local body = ev.entry.post.body
  if body ~= "busy" and body ~= "free" then return end
  zeno.post{
    to = "p1", between = { "p1", "p2" }, about = zeno.pane("p2"),
    operation = body, unless = { "out_of_reach" }, body = "helper notice: " .. body,
  }
end)
"#;
    let (near, far) = (Daemon::start_detecting(), Daemon::start_detecting());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    far.set_agent_state("p1", proto::AgentState::Working);
    let mut logging = following(&near);
    let _holding = link(&near, &far, &mut logging, 1);
    make(&mut near_control, helper("p2", "p1", among_helpers("t1", "p1's helpers")));
    near.run_agent("p2");
    crate::pushed_plugins::pushed(
        &mut near_control,
        vec![crate::pushed_plugins::init_lua(init)],
        &serde_json::Value::Null,
    );
    let trigger = named("trigger");
    join(&mut near_control, &trigger, "trigger", "test");
    join(&mut near_control, &named("reader"), "reader", "test");

    let notice = |control: &mut Control, body| {
        expect(control, post(&trigger, Some("test"), &[], body), proto::Outcome::Done);
    };
    until_some("the parent's working state to reach the helper's daemon", || {
        linked_parent(&near).filter(|parent| parent.state() == api::PaneState::Working)
    });
    notice(&mut near_control, "busy");
    let ended = |line: &str| {
        line.contains(r#""event":"verb.ended""#) && line.contains(r#""operation":"busy""#)
    };
    let lines = logging.logged_matching_until(ended, LINKING);
    let refused = &lines.iter().find(|line| ended(&line.line)).unwrap().line;
    assert!(refused.contains(r#""guard":"out_of_reach""#), "{refused}");
    assert!(read(&mut far_control, &in_pane("p1")).0.is_empty());

    far.set_agent_state("p1", proto::AgentState::Idle);
    until_some("the parent's finished turn to reach the helper's daemon", || {
        linked_parent(&near)
            .filter(|parent| matches!(parent.state(), api::PaneState::Idle | api::PaneState::Done))
    });
    notice(&mut near_control, "free");
    let messages = read_once_some_arrive(&mut far_control, &in_pane("p1"));
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].ends_with(": helper notice: free"), "{messages:?}");
}

/// A helper on the far machine that blocks while its parent on the near one is at work waits for
/// the parent to come free before its parent is told, as it does with a parent on its own machine:
/// a dialog answered meanwhile is never told, and one still open is told once the parent is idle.
#[test]
fn a_helper_waits_for_its_busy_parent_on_the_linked_machine_and_tells_only_what_still_holds() {
    let near = Daemon::start_detecting();
    let far = Daemon::start_detecting();
    configure_policies(
        &far,
        serde_json::json!({"helpers": {"settle": "1s", "escalate_after": "3m"}}),
    );
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut near_control, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let _holding = link(&near, &far, &mut near_log, 1);
    make(&mut far_control, helper("p2", "p1", among_helpers("t1", "p1's helpers")));
    far.run_agent("p2");
    expect(&mut near_control, post(&in_pane("p1"), None, &["p2"], "a brief"), proto::Outcome::Done);
    read(&mut far_control, &in_pane("p2"));
    read(&mut near_control, &in_pane("p1"));

    near.set_agent_state("p1", proto::AgentState::Working);
    far.set_agent_state("p2", proto::AgentState::Working);
    far.set_agent_state("p2", proto::AgentState::Blocked);
    far_log.logged_until(r#""event":"plugin.helpers.held""#, LINKING);
    far.set_agent_state("p2", proto::AgentState::Working);
    near.set_agent_state("p1", proto::AgentState::Idle);
    // Proving a negative: three times the second `settle` waits before telling. A notice later than
    // that is counted with the one below.
    std::thread::sleep(Duration::from_secs(3));
    let (told, _) = read(&mut near_control, &in_pane("p1"));
    assert_eq!(told, Vec::<String>::new(), "a dialog answered while the parent worked was told");

    near.set_agent_state("p1", proto::AgentState::Working);
    far.set_agent_state("p2", proto::AgentState::Blocked);
    let held = r#""event":"plugin.helpers.held""#;
    far_log.logged_times_until(held, 2, LINKING);
    near.set_agent_state("p1", proto::AgentState::Idle);
    far_log.logged_until(r#""event":"plugin.helpers.told""#, LINKING);
    let told = read_once_some_arrive(&mut near_control, &in_pane("p1"));
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(" is blocked at a dialog: "), "{told:?}");
}

#[test]
fn a_linked_parent_with_live_tool_hooks_hears_its_helper_mid_turn() {
    let (near, far) = (Daemon::start_detecting(), Daemon::start_detecting());
    configure_policies(&far, serde_json::json!({"helpers": {"settle": "1s"}}));
    let (mut local, mut remote) = (near.connect(), far.connect());
    make(&mut local, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let _holding = link(&near, &far, &mut near_log, 1);
    wait_for_links(&mut far_log, 1);
    make(&mut remote, helper("p2", "p1", among_helpers("t1", "p1's helpers")));
    far.run_agent("p2");
    let parent = in_pane("p1");
    expect(&mut local, post(&parent, None, &["p2"], "a brief"), proto::Outcome::Done);
    read(&mut remote, &in_pane("p2"));
    near.set_agent_state("p1", proto::AgentState::Working);
    let hook = || {
        msg(
            &parent,
            Asked::Read(msg_request::Read {
                hook: msg_request::read::Hook::AtWork.into(),
                ..Default::default()
            }),
        )
    };
    expect(&mut local, hook(), proto::Outcome::Done);
    far.set_agent_state("p2", proto::AgentState::Blocked);
    until_some("the linked parent's hook to read its helper's notice", || {
        let answer = expect(&mut local, hook(), proto::Outcome::Done);
        let Some(Answer::Entries(entries)) = &msg_answer(&answer).answer else {
            return None;
        };
        entries
            .groups
            .iter()
            .flat_map(|group| &group.entries)
            .any(|entry| {
                matches!(&entry.what, Some(msg_answer::entry::What::Post(post))
                if post.body.contains(" is blocked at a dialog: "))
            })
            .then_some(())
    });
    assert_eq!(snapshot(&mut local).panes[0].agent_state(), proto::AgentState::Working);
}

#[test]
fn a_pane_closed_by_its_unread_author_on_a_linked_machine_is_no_stall() {
    let (near, far) = (Daemon::start_detecting(), Daemon::start_detecting());
    let (mut local, mut remote) = (near.connect(), far.connect());
    make(&mut local, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let _holding = link(&near, &far, &mut near_log, 1);
    wait_for_links(&mut far_log, 1);
    for (pane_id, by) in [("p2", "p1"), ("p3", "")] {
        make(&mut remote, create(pane_id, in_new_tab(pane_id)));
        far.run_agent(pane_id);
        let group = format!("review-{pane_id}");
        let reader = in_pane(pane_id);
        join(&mut remote, &reader, pane_id, &group);
        let author = in_pane("p1");
        let replica = join(&mut local, &author, "reviewer", &group);
        assert_eq!(replica, format!("{group}@far"));
        expect(
            &mut local,
            post(&author, Some(&replica), &[pane_id], "Thanks"),
            proto::Outcome::Done,
        );
        expect(&mut remote, close_request_by(pane_id, by), proto::Outcome::Done);
        let closed = |line: &str| {
            line.contains(r#""event":"msg.pane.closed""#)
                && line.contains(&format!(r#""pane":"{pane_id}""#))
        };
        let lines = far_log.logged_matching_until(closed, LINKING);
        assert!(lines.iter().any(|line| closed(&line.line)), "{lines:?}");
        let asked = Asked::Who(msg_request::Who { group: Some(group) });
        let answer = expect(&mut remote, msg(&named("app"), asked), proto::Outcome::Done);
        let Some(Answer::Members(members)) = &msg_answer(&answer).answer else {
            panic!("{answer:?}");
        };
        let member = members.members.iter().find(|member| member.name == pane_id).unwrap();
        assert_eq!(member.unread.is_empty(), !by.is_empty(), "{member:?}");
    }
}

#[test]
fn a_declared_wait_can_end_on_a_sender_from_the_linked_machine() {
    let near = Daemon::start_detecting();
    let far = Daemon::start_detecting();
    let (mut local, mut remote) = (near.connect(), far.connect());
    make(&mut local, create("p1", in_new_tab("t1")));
    make(&mut remote, create("p2", in_new_tab("t2")));
    near.run_agent("p1");
    far.run_agent("p2");
    let mut logging = following(&near);
    let _holding = link(&near, &far, &mut logging, 1);
    let sender = callsign(&mut remote, "p2");
    let report = proto::pane_request::Report {
        pane: "p1".to_string(),
        waiting: Some("the remote review".to_string()),
        waiting_until_message_from: Some(format!("{sender}@far")),
        ..Default::default()
    };
    expect(&mut local, pane(proto::pane_request::Request::Report(report)), proto::Outcome::Done);
    assert!(snapshot(&mut local).panes[0].facts.as_ref().unwrap().waiting.is_some());
    expect(
        &mut remote,
        post(&in_pane("p2"), None, &["p1"], "review complete"),
        proto::Outcome::Done,
    );
    until_some("the remote sender to end the wait", || {
        snapshot(&mut local).panes[0]
            .facts
            .as_ref()
            .is_none_or(|facts| facts.waiting.is_none())
            .then_some(())
    });
}

#[test]
fn a_linked_sender_closing_removes_only_that_sender_and_ends_the_wait_quietly() {
    let (near, far) = (Daemon::start_detecting(), Daemon::start_detecting());
    let (mut local, mut remote) = (near.connect(), far.connect());
    make(&mut local, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    for pane_id in ["p2", "p3", "p4"] {
        make(&mut remote, create(pane_id, in_new_tab(pane_id)));
        far.run_agent(pane_id);
    }
    join(&mut remote, &in_pane("p2"), "reviewer", "review");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let _holding = link(&near, &far, &mut near_log, 1);
    wait_for_links(&mut far_log, 1);
    let last = format!("{}@far", callsign(&mut remote, "p3"));
    let report = proto::pane_request::Report {
        pane: "p1".into(),
        waiting: Some("either review".into()),
        waiting_until_messages_from: vec!["reviewer@far".into(), last],
        ..Default::default()
    };
    expect(&mut local, pane(proto::pane_request::Request::Report(report)), proto::Outcome::Done);
    let waiting = |local: &mut Control| snapshot(local).panes[0].facts.clone();
    assert_eq!(waiting(&mut local).unwrap().waiting_until_messages_from.len(), 2);
    expect(&mut remote, close_request("p4"), proto::Outcome::Done);
    expect(&mut remote, close_request("p2"), proto::Outcome::Done);
    until_some("only the closed sender to leave the wait", || {
        let facts = waiting(&mut local)?;
        (facts.waiting.is_some() && facts.waiting_until_messages_from == ["p3@far"]).then_some(())
    });
    expect(&mut remote, close_request("p3"), proto::Outcome::Done);
    until_some("the last linked sender's close to end the wait", || {
        waiting(&mut local).is_none_or(|facts| facts.waiting.is_none()).then_some(())
    });
    assert!(read(&mut local, &in_pane("p1")).0.is_empty());
    assert!(rung(&near).is_empty());
}

#[test]
fn a_link_does_not_replay_a_senders_close_from_while_it_was_down() {
    let (near, far) = (Daemon::start_held(), Daemon::start_held());
    let (mut local, mut remote) = (near.connect(), far.connect());
    make(&mut local, create("p1", in_new_tab("t1")));
    make(&mut remote, create("p2", in_new_tab("t2")));
    near.run_agent("p1");
    far.run_agent("p2");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    wait_for_links(&mut far_log, 1);
    let report = proto::pane_request::Report {
        pane: "p1".into(),
        waiting: Some("the remote review".into()),
        waiting_until_message_from: Some("p2@far".into()),
        ..Default::default()
    };
    expect(&mut local, pane(proto::pane_request::Request::Report(report)), proto::Outcome::Done);
    cut(holding, &mut near_log, &mut far_log, 1);
    expect(&mut remote, close_request("p2"), proto::Outcome::Done);
    far.settle();
    let _holding = link(&near, &far, &mut near_log, 2);
    wait_for_links(&mut far_log, 2);
    near.settle();
    let waiting = snapshot(&mut local).panes[0].facts.clone().unwrap();
    assert_eq!(waiting.waiting.as_deref(), Some("the remote review"));
    assert_eq!(waiting.waiting_until_messages_from, ["p2@far"]);
}

/// An agent on the dialed machine waits on the person, who is homed on the near one: their
/// answer, carried across, ends the wait.
#[test]
fn a_declared_wait_on_the_human_ends_with_their_message_from_the_linked_machine() {
    let near = daemon();
    let far = Daemon::start_detecting();
    let mut remote = far.connect();
    make(&mut remote, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    let mut logging = following(&near);
    let _holding = link(&near, &far, &mut logging, 1);
    let report = proto::pane_request::Report {
        pane: "p1".to_string(),
        waiting: Some("the person's answer".to_string()),
        waiting_until_message_from: Some("@human".to_string()),
        ..Default::default()
    };
    expect(&mut remote, pane(proto::pane_request::Request::Report(report)), proto::Outcome::Done);
    let waiting = || snapshot(&mut far.connect()).panes[0].facts.clone().and_then(|f| f.waiting);
    assert!(waiting().is_some());
    let person = msg_request::Caller::default();
    expect(&mut remote, post(&person, None, &["p1"], "go ahead"), proto::Outcome::Done);
    until_some("the person's message to end the wait", || waiting().is_none().then_some(()));
}

/// A pane's name is matched as typed before this machine's own name is taken off it, so a pane
/// named `invoice@far` keeps its posts once a link tells this machine it is `far`, rather than
/// losing them to the pane named `invoice`. The human and a pane's id keep theirs too: a pane
/// named `@human@far` or `p2@far` reaches neither the person's posts nor pane `p2`'s.
#[test]
fn a_pane_named_with_this_machines_name_keeps_its_posts_once_linked() {
    let (near, far) = (daemon(), Daemon::start_detecting());
    let mut far_control = far.connect();
    let labels = [("p1", "invoice@far"), ("p2", "invoice"), ("p3", "@human@far"), ("p4", "p2@far")];
    for (id, label) in labels {
        let tab = format!("t-{id}");
        let labeled = proto::pane_request::Create {
            name: Some(label.to_string()),
            ..create(id, in_new_tab(&tab))
        };
        make(&mut far_control, labeled);
    }
    let reaches = |control: &mut Control, to: &str| {
        let posted = expect(
            control,
            post(&named("auditor"), None, &[to], "the totals"),
            proto::Outcome::Done,
        );
        let [(name, _)] = reached(&posted).try_into().unwrap_or_else(|r| panic!("{to}: {r:?}"));
        name
    };
    assert_eq!(reaches(&mut far_control, "invoice@far"), "p1");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let _holding = link(&near, &far, &mut near_log, 1);
    // The far daemon learns what the near one calls it once it has linked too.
    far_log.logged_until("msg.peer.linked", LINKING);
    assert_eq!(reaches(&mut far_control, "invoice@far"), "p1", "the link moved its post");
    assert_eq!(reaches(&mut far_control, "p2@far"), "p2", "a label took a pane id's post");
    let human = reaches(&mut far_control, "@human@far");
    assert!(human.starts_with("@human"), "a label took the person's post: {human}");
}

fn report_unnumbered_parent_close(control: &mut Control) {
    expect(
        control,
        pane(proto::pane_request::Request::ParentClosed(proto::pane_request::MakerClosed {
            parent: "p1".into(),
            called: Some("the parent".into()),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
}

#[test]
fn an_unnumbered_parent_close_still_closes_its_helper_at_rest() {
    let near = Daemon::start_detecting();
    configure_policies(&near, serde_json::json!({"helpers": {"settle": "1s"}}));
    let mut control = near.connect();
    let mut window = near.connect();
    expect(&mut window, attending_request(), proto::Outcome::Done);
    make(&mut control, helper("p2", "p1", among_helpers("t2", "p1's helpers")));
    near.run_agent("p2");
    near.set_agent_state("p2", proto::AgentState::Working);

    report_unnumbered_parent_close(&mut control);
    let orphan = crate::api_panes::current_pane(&near, "p2").orphan.expect("orphan episode");
    assert!(orphan.number > 0);
    assert_eq!(orphan.parent_closing, 0);
    assert_eq!(orphan.parent_label.as_deref(), Some("the parent"));
    assert_eq!(snapshot(&mut control).panes[0].pane, "p2");

    let mut logging = following(&near);
    logging.logged_until(r#""event":"plugin.helpers.orphans_told""#, LINKING);
    let human = snapshot(&mut control).human;
    assert!(human.iter().any(|notice| notice.said.contains("the parent closed")), "{human:?}");
    near.set_agent_state("p2", proto::AgentState::Idle);
    logging.logged_until(r#""event":"daemon.helper.closed_with_parent""#, LINKING);
    let closed = snapshot(&mut control).closed;
    assert!(closed.iter().any(|closed| closed.pane == "p2" && closed.closed_with_parent));
}

/// A window relays a parent's close with the time the parent's daemon gave it, by a clock that may
/// be an hour ahead of this one. The helper's orphan is dated by this daemon's clock, which the
/// helpers watch times it by: the person is told, and the helper closes once at rest, after
/// `settle` rather than an hour later.
#[test]
fn a_parent_close_timed_by_a_clock_an_hour_ahead_still_closes_its_helper_at_rest() {
    let near = Daemon::start_detecting();
    configure_policies(&near, serde_json::json!({"helpers": {"settle": "1s"}}));
    let mut control = near.connect();
    let mut window = near.connect();
    expect(&mut window, attending_request(), proto::Outcome::Done);
    make(&mut control, helper("p2", "p1", among_helpers("t2", "p1's helpers")));
    near.run_agent("p2");
    near.set_agent_state("p2", proto::AgentState::Working);

    let an_hour = Duration::from_hours(1);
    let ahead_ms = u64::try_from(
        (std::time::SystemTime::now() + an_hour)
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let closed = proto::pane_request::MakerClosed {
        parent: "p1".into(),
        called: Some("the parent".into()),
        number: Some(1),
        at_ms: Some(ahead_ms),
    };
    let closed = pane(proto::pane_request::Request::ParentClosed(closed));
    expect(&mut control, closed, proto::Outcome::Done);
    let orphan = crate::api_panes::current_pane(&near, "p2").orphan.expect("orphan episode");
    assert_eq!(orphan.parent_closing, 1);
    let ahead_by_ms = ahead_ms.saturating_sub(orphan.since_ms);
    assert!(ahead_by_ms > 50 * 60 * 1000, "dated by the parent's clock: {orphan:?}");

    let mut logging = following(&near);
    logging.logged_until(r#""event":"plugin.helpers.orphans_told""#, LINKING);
    let human = snapshot(&mut control).human;
    assert!(human.iter().any(|notice| notice.said.contains("the parent closed")), "{human:?}");
    near.set_agent_state("p2", proto::AgentState::Idle);
    logging.logged_until(r#""event":"daemon.helper.closed_with_parent""#, LINKING);
    let closed = snapshot(&mut control).closed;
    assert!(closed.iter().any(|closed| closed.pane == "p2" && closed.closed_with_parent));
}

#[test]
fn a_reopened_parent_reclaims_helpers_from_an_unnumbered_close() {
    let near = Daemon::start_detecting();
    let far = Daemon::start_detecting();
    configure_policies(&near, serde_json::json!({"helpers": {"settle": "1s"}}));
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    for (pane, tab) in [("p2", "t2"), ("p3", "t3")] {
        make(&mut near_control, helper(pane, "p1", among_helpers(tab, "p1's helpers")));
        near.run_agent(pane);
    }
    near.set_agent_state("p3", proto::AgentState::Working);

    expect(&mut far_control, close_request("p1"), proto::Outcome::Done);
    crate::reopen::reopened(&mut far_control, "p1", "t1");
    let mut logging = following(&near);
    let _holding = link(&near, &far, &mut logging, 1);
    until_some("the near daemon to see the earlier reopening", || {
        near.api()
            .subscribe(&[api::Topic::Panes])
            .snapshot()
            .panes
            .iter()
            .find(|pane| pane.pane == "p1")?
            .reopened_after
    });

    report_unnumbered_parent_close(&mut near_control);
    logging.logged_until(r#""event":"daemon.helper.closed_with_parent""#, LINKING);
    let left = snapshot(&mut near_control).panes;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].pane, "p3");
    let orphan = crate::api_panes::current_pane(&near, "p3").orphan.expect("open orphan");
    assert_eq!(orphan.parent_closing, 0);

    expect(&mut far_control, close_request("p1"), proto::Outcome::Done);
    crate::reopen::reopened(&mut far_control, "p1", "t1");
    until_some("the parent to reclaim both helpers", || {
        let panes = snapshot(&mut near_control).panes;
        ["p2", "p3"]
            .iter()
            .all(|name| panes.iter().any(|pane| pane.pane == *name && !pane.parent_closed))
            .then_some(())
    });
}

/// The far parent closes, reopens and closes again before the link delivers any of it. The
/// reopening then delivered came before the second close, so it gives back neither a helper
/// orphaned by the first close nor one orphaned by the second, reported without its number. The
/// next reopening gives back both.
#[test]
fn a_reopening_from_before_a_parents_last_close_does_not_reclaim_its_helpers() {
    let near = Daemon::start_detecting();
    let far = daemon();
    let (held, holds) = std::sync::mpsc::channel();
    let (release_first, first) = std::sync::mpsc::channel();
    let (release_second, second) = std::sync::mpsc::channel();
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(HoldPeerFrame {
            matches: says_a_pane_closed,
            held,
            releases: std::sync::Mutex::new([first, second].into()),
        }),
    );
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("p1", in_new_tab("t1")));
    make(&mut near_control, helper("numbered", "p1", among_helpers("t2", "p1's helpers")));
    let mut logging = following(&near);
    let _holding = link_at(&near, relay.socket_path(), &mut logging, 1);
    until_some("the near daemon to see the parent", || linked_parent(&near));

    expect(&mut far_control, confirmed_close_request("p1", &["numbered"]), proto::Outcome::Done);
    holds.recv_timeout(LINKING).expect("the first close reached the relay");
    let first_close = proto::pane_request::MakerClosed {
        parent: "p1".into(),
        number: Some(1),
        at_ms: Some(1),
        ..Default::default()
    };
    let first_close = pane(proto::pane_request::Request::ParentClosed(first_close));
    expect(&mut near_control, first_close, proto::Outcome::Done);
    make(&mut near_control, helper("unnumbered", "p1", among_helpers("t3", "p1's helpers")));
    crate::reopen::reopened(&mut far_control, "p1", "t1");
    expect(
        &mut far_control,
        confirmed_close_request("p1", &["numbered", "unnumbered"]),
        proto::Outcome::Done,
    );
    report_unnumbered_parent_close(&mut near_control);

    release_first.send(()).unwrap();
    holds.recv_timeout(LINKING).expect("the second close reached the relay");
    until_some("the near daemon to see the reopening", || linked_parent(&near)?.reopened_after);
    let mut orphans = || {
        let panes = snapshot(&mut near_control).panes;
        panes.iter().filter(|pane| pane.parent_closed).count()
    };
    assert_eq!(orphans(), 2, "given back to a parent that has closed again");

    release_second.send(()).unwrap();
    until_some("the near daemon to see the second close", || {
        linked_parent(&near).is_none().then_some(())
    });
    assert_eq!(orphans(), 2, "given back to a parent that has closed again");
    crate::reopen::reopened(&mut far_control, "p1", "t1");
    until_some("the parent to reclaim its helpers", || (orphans() == 0).then_some(()));
}

fn says_a_pane_closed(frame: &proto::peer_frame::Frame) -> bool {
    let proto::peer_frame::Frame::Api(carried) = frame else { return false };
    carried.yours
        && api::DaemonMessage::decode(carried.frame.as_slice()).is_ok_and(|message| {
            matches!(
                message.message,
                Some(api::daemon_message::Message::Event(api::Event {
                    event: Some(api::event::Event::PaneClosed(_)),
                    ..
                }))
            )
        })
}

/// The parent `p1` as the near daemon reads it from the far one.
fn linked_parent(near: &Daemon) -> Option<api::Pane> {
    let subscribed = near.api().subscribe(&[api::Topic::Panes]);
    subscribed.snapshot().panes.iter().find(|pane| pane.pane == "p1").cloned()
}

/// A parent that closes on the far machine while no link is up leaves its helpers' notice for
/// the person waiting there, since the person is homed on the near machine; once the link is
/// back the near daemon has it, with Zeno's words for the banner (MIP-7, section 6; Fencil:
/// helpers-close-with-maker).
#[test]
fn a_parent_closing_on_the_linked_machine_reaches_the_person_once_linked() {
    let near = daemon();
    let far = Daemon::start_detecting();
    configure_policies(&far, serde_json::json!({"helpers": {"settle": "1s"}}));
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    let parent = snapshot(&mut far_control).panes[0].callsign.clone().expect("parent callsign");
    let quiet = proto::pane_request::Create {
        quiet: true,
        ..helper("p2", "p1", among_helpers("t2", "p1's helpers"))
    };
    make(&mut far_control, quiet);
    far.run_agent("p2");
    far.set_agent_state("p2", proto::AgentState::Working);
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    cut(holding, &mut near_log, &mut far_log, 1);

    expect(&mut far_control, confirmed_close_request("p1", &["p2"]), proto::Outcome::Done);
    let helper = crate::api_panes::current_pane(&far, "p2");
    assert!(helper.orphan.is_some(), "{helper:?}");
    // Proving a negative: twice the second `settle` waits before telling.
    std::thread::sleep(Duration::from_secs(2));
    assert!(snapshot(&mut near_control).human.is_empty(), "told before the link was back");

    let _holding = link(&near, &far, &mut near_log, 2);
    far_log.logged_until(r#""event":"plugin.helpers.orphans_told""#, LINKING);
    let told = until_some("the near daemon to hold the notice", || {
        snapshot(&mut near_control).human.into_iter().find(|told| told.count == 1)
    });
    assert_eq!(told.group, format!("{}@far", zeno_msg::pair_group(&["@human", &parent])));
    assert!(told.said.contains(" closed; its helper "), "{told:?}");
    assert!(told.said.contains("--helpers-of p1"), "{told:?}");
    assert_eq!(told.helpers_of.as_deref(), Some("p1"), "{told:?}");
}

#[test]
fn a_long_dialog_can_reach_the_person_after_its_pending_stall_banner_is_refused() {
    let near = Daemon::start_detecting();
    let far = daemon();
    configure_policies(
        &near,
        serde_json::json!({
            "stalls": {"after": "1s", "escalate_after": "3s", "long_block_after": "5s"}
        }),
    );
    let (held, waiting) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(HoldPeerFrame {
            matches: |frame| {
                is_reply(
                    frame,
                    |reply| matches!(reply, proto::peer_reply::Reply::Refused(error) if error.code == "store"),
                )
            },
            held,
            releases: std::sync::Mutex::new([released].into()),
        }),
    );
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut near_control, create("p1", in_new_tab("t1")));
    near.run_agent("p1");
    let mut near_log = following(&near);
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 1);

    let person = msg_request::Caller::default();
    let worker = in_pane("p1");
    let director = named("director");
    join(&mut far_control, &named("host"), "host", "dialog");
    join(&mut near_control, &person, "@human", "dialog@far");
    join(&mut near_control, &worker, "worker", "dialog@far");
    join(&mut near_control, &director, "director", "briefing");
    join(&mut near_control, &worker, "worker", "briefing");

    // The conversation's home refuses the first post, and the relay holds that answer until
    // the standalone watch has tried to tell the person about the same dialog.
    let group_log = far.socket_path().with_extension("msg").join("groups/dialog.log");
    let saved_log = group_log.with_extension("saved");
    std::fs::rename(&group_log, &saved_log).unwrap();
    std::fs::create_dir(&group_log).unwrap();
    near.set_agent_state("p1", proto::AgentState::Blocked);
    expect(
        &mut near_control,
        post(&director, Some("briefing"), &["worker"], "a brief"),
        proto::Outcome::Done,
    );
    waiting.recv_timeout(LINKING).expect("the group's home refused the post");

    let clear =
        Asked::Read(msg_request::Read { group: Some("briefing".into()), ..Default::default() });
    expect(&mut near_control, msg(&worker, clear), proto::Outcome::Done);
    let lines = near_log.logged_times_until(r#""operation":"blocked:p1:"#, 2, LINKING);
    assert!(
        lines.iter().any(|line| {
            line.line.contains(r#""operation":"blocked:p1:"#)
                && line.line.contains(r#""event":"verb.ended""#)
                && line.line.contains(r#""reason":"busy""#)
        }),
        "{lines:?}"
    );

    std::fs::remove_dir(&group_log).unwrap();
    std::fs::rename(&saved_log, &group_log).unwrap();
    release.send(()).unwrap();
    let told = read_once_some_arrive(&mut near_control, &person);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("dialog@far @zeno"), "{told:?}");
    assert!(told[0].contains("has been at a dialog"), "{told:?}");
}

/// A member on the far machine that holds up a group kept on the near one is told of where the
/// group is kept. The far daemon supplies the member's facts, and the near daemon posts a notice
/// naming the far member as the group does.
#[test]
fn a_stall_on_the_far_machine_is_told_in_a_group_kept_on_the_near_one() {
    let near = daemon();
    let far = Daemon::start_detecting();
    configure_policies(&near, serde_json::json!({"stalls": {"after": "12s"}}));
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    assert_eq!(join(&mut near_control, &named("integrator"), "integrator", "crew"), "crew");
    join(&mut far_control, &named("local"), "local", "crew");
    let mut far_log = following(&far);
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    let linked = far_log.logged_until(r#""event":"msg.peer.linked""#, LINKING);
    let linked = linked.iter().find(|line| line.line.contains("msg.peer.linked")).unwrap();
    let linked: serde_json::Value = serde_json::from_str(&linked.line).unwrap();
    let far_replica = format!("crew@{}", linked["machine"].as_str().unwrap());

    let in_p1 = msg_request::Caller { pane: Some("p1".to_string()), ..Default::default() };
    let asked = Asked::Join(msg_request::Join { name: None, group: Some(far_replica) });
    expect(&mut far_control, msg(&in_p1, asked), proto::Outcome::Done);
    expect(
        &mut near_control,
        post(&named("integrator"), Some("crew"), &[], "a brief"),
        proto::Outcome::Done,
    );

    near_log.logged_until(r#""event":"plugin.stalls.told""#, Duration::from_mins(1));
    let (messages, _) = read(&mut near_control, &named("integrator"));
    assert_eq!(messages.len(), 1, "{messages:?}");
    let told = &messages[0];
    assert!(told.starts_with("crew @zeno: "), "{told}");
    assert!(told.contains("@far (p1@far) has not read #4, from integrator,"), "{told}");
}

fn a_remote_poster_with_live_hooks(wait_for_idle: bool) {
    let near = Daemon::start_detecting();
    let registration_hold = near.root().join("hold-far-peer-registration");
    std::fs::write(&registration_hold, "").unwrap();
    let far = Daemon::start_detecting_with(&[(
        "ZENO_DAEMON_PEER_REGISTRATION_HOLD",
        registration_hold.to_str().unwrap(),
    )]);
    configure_policies(&near, serde_json::json!({"stalls": {"after": "500ms"}}));
    let (mut home, mut author) = (near.connect(), far.connect());
    make(&mut home, create("p1", in_new_tab("t1")));
    make(&mut author, create("p2", in_new_tab("t2")));
    near.run_agent("p1");
    far.run_agent("p2");
    let participant =
        |pane: &str| msg_request::Caller { pane: Some(pane.into()), ..Default::default() };
    let (worker, poster) = (participant("p1"), participant("p2"));
    join(&mut home, &worker, "worker", "crew");
    let names = |names: &[&str]| msg_request::Names {
        names: names.iter().map(|name| (*name).to_string()).collect(),
    };
    let policy = msg_request::Policy {
        ring: [("*".into(), names(&["*", "@human"]))].into(),
        allow: [("*".into(), names(&["*"]))].into(),
        membership: vec!["*".into()],
        delivery: Some(
            if wait_for_idle { proto::Delivery::WhenIdle } else { proto::Delivery::Now }.into(),
        ),
        ..Default::default()
    };
    expect(
        &mut home,
        msg(
            &worker,
            Asked::GroupSet(msg_request::GroupSet {
                group: "crew".into(),
                policy: Some(policy),
                ..Default::default()
            }),
        ),
        proto::Outcome::Done,
    );
    let mut logging = following(&near);
    let mut far_log = following(&far);
    let _link = link(&near, &far, &mut logging, 1);
    std::fs::remove_file(&registration_hold).unwrap();
    wait_for_links(&mut far_log, 1);
    let replica = join(&mut author, &poster, "poster", "crew");
    assert!(replica.starts_with("crew@"), "poster joined local group {replica}");
    near.set_agent_state("p1", proto::AgentState::Blocked);
    far.set_agent_state("p2", proto::AgentState::Working);
    let tool_read = || {
        Asked::Read(msg_request::Read {
            group: Some(replica.clone()),
            hook: msg_request::read::Hook::AtWork as i32,
            ..Default::default()
        })
    };
    expect(&mut author, msg(&poster, tool_read()), proto::Outcome::Done);
    expect(
        &mut author,
        post(&poster, Some(&replica), &["worker"], "a brief"),
        proto::Outcome::Done,
    );

    if wait_for_idle {
        let held = r#""event":"plugin.stalls.held""#;
        let lines = logging.logged_until(held, LINKING);
        assert!(lines.iter().any(|line| line.line.contains(held)), "no notice was held");
        assert!(!lines.iter().any(|line| line.line.contains("plugin.stalls.told")), "told at work");
        far.set_agent_state("p2", proto::AgentState::Idle);
    }
    let told = r#""event":"plugin.stalls.told""#;
    let lines = logging.logged_until(told, LINKING);
    assert!(lines.iter().any(|line| line.line.contains(told)), "no notice was posted");
    if wait_for_idle {
        until_some("the linked poster's idle notice", || {
            let (read, _) = read(&mut author, &poster);
            read.iter()
                .any(|line| line.contains("@zeno") && line.contains("has not read"))
                .then_some(())
        });
    } else {
        until_some("the notice handed to the linked poster's at-work hook", || {
            let answered = expect(&mut author, msg(&poster, tool_read()), proto::Outcome::Done);
            let Some(Answer::Entries(entries)) = &msg_answer(&answered).answer else {
                panic!("{answered:?}")
            };
            entries.groups.iter().any(|group| group.entries.iter().any(|entry| {
                matches!(&entry.what, Some(msg_answer::entry::What::Post(post)) if zeno_msg::is_zeno(&post.author))
            })).then_some(())
        });
    }
}

#[test]
fn a_stall_notice_reaches_a_remote_poster_through_its_work_hook() {
    a_remote_poster_with_live_hooks(false);
}

#[test]
fn a_stall_notice_waits_for_a_remote_poster_in_a_when_idle_group() {
    a_remote_poster_with_live_hooks(true);
}

/// An agent on the far machine that names itself while the link is down takes its pane's place
/// in a group kept on the near one once the link is back. Another that names itself by joining a
/// group kept there is renamed once the near daemon takes the join: it posts as the name.
#[test]
fn an_agent_named_while_the_link_is_down_takes_its_panes_place_once_it_is_back() {
    let near = daemon();
    let far = Daemon::start_detecting();
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    for pane in ["p1", "p2"] {
        make(&mut far_control, create(pane, in_new_tab(&format!("t-{pane}"))));
        far.run_agent(pane);
    }
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");
    let posted = expect(
        &mut near_control,
        post(&named("builder"), None, &["p1"], "a brief"),
        proto::Outcome::Done,
    );
    let Some(Answer::Posted(posted)) = &msg_answer(&posted).answer else { panic!("posted") };
    let pair = posted.group.clone();
    assert_eq!(who(&mut near_control, &pair).len(), 2);
    cut(holding, &mut near_log, &mut far_log, 1);

    let named_itself =
        Asked::Join(msg_request::Join { name: Some("tracer".to_string()), group: None });
    expect(&mut far_control, msg(&in_pane("p1"), named_itself), proto::Outcome::Done);
    far_log.logged_until(r#""event":"msg.fold.owed""#, LINKING);
    let members = who(&mut near_control, &pair);
    assert!(members.iter().any(|(name, _)| name == "p1@far"), "{members:?}");

    let _holding = link(&near, &far, &mut near_log, 2);
    let members = until_some("the near daemon to list the name in the pane's place", || {
        let members = who(&mut near_control, &pair);
        members.iter().any(|(name, _)| name == "tracer@far").then_some(members)
    });
    assert!(!members.iter().any(|(name, _)| name == "p1@far"), "{members:?}");

    let there = join(&mut far_control, &in_pane("p2"), "critic", "review");
    expect(&mut far_control, post(&in_pane("p2"), Some(&there), &[], "done"), proto::Outcome::Done);
    let (messages, _) = read(&mut near_control, &named("builder"));
    assert!(messages.contains(&"review critic@far: done".to_string()), "{messages:?}");
}

#[test]
fn an_unrelated_replica_catches_up_before_an_owed_fold_is_retried() {
    use proto::peer_call::Call;
    use proto::peer_frame::Frame;
    use std::sync::{Arc, Mutex, mpsc};

    let (near, far) = (daemon(), Daemon::start_detecting());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("p1", in_new_tab("agents")));
    far.run_agent("p1");
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    wait_for_links(&mut far_log, 1);
    let builder = named("builder");
    let critic = named("critic");
    join(&mut near_control, &builder, "builder", "review");
    let replica = join(&mut far_control, &critic, "critic", "review");
    let posted =
        expect(&mut near_control, post(&builder, None, &["p1"], "brief"), proto::Outcome::Done);
    let Some(Answer::Posted(posted)) = &msg_answer(&posted).answer else { panic!("posted") };
    let pair = posted.group.clone();
    join(&mut near_control, &builder, "builder", "staff");
    let members = Asked::GroupMembers(msg_request::GroupMembers {
        group: "staff".into(),
        add: vec!["p1".into()],
        remove: Vec::new(),
    });
    expect(&mut near_control, msg(&builder, members), proto::Outcome::Done);
    cut(holding, &mut near_log, &mut far_log, 1);

    let rename = Asked::Join(msg_request::Join { name: Some("tracer".into()), group: None });
    expect(&mut far_control, msg(&in_pane("p1"), rename), proto::Outcome::Done);
    expect(&mut near_control, post(&builder, Some("review"), &[], "missed"), proto::Outcome::Done);

    let (held, holds) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (fold, fold_held) = mpsc::channel();
    let (later_fold, later_fold_held) = mpsc::channel();
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        Arc::new(HoldPeerFrame {
            matches: |frame| match frame {
                Frame::Call(call) => match &call.call {
                    Some(Call::Since(since)) => since.group == "review",
                    Some(Call::Join(join)) => join.was.is_some(),
                    _ => false,
                },
                _ => false,
            },
            held,
            releases: Mutex::new([released, fold_held, later_fold_held].into()),
        }),
    );
    let holding = link_at(&near, relay.socket_path(), &mut near_log, 2);
    let first = holds.recv_timeout(LINKING).expect("a catch-up or fold reached the link");
    assert!(
        matches!(&first, Frame::Call(call) if matches!(call.call, Some(Call::Since(_)))),
        "the first call was {first:?}"
    );
    release.send(()).unwrap();
    let next_fold = || match holds.recv_timeout(LINKING).expect("the fold reached the link") {
        Frame::Call(proto::PeerCall { call: Some(Call::Join(join)), .. }) => join.group,
        other => panic!("expected a fold, got {other:?}"),
    };
    let first_fold_group = next_fold();
    let host = replica.trim_start_matches("review@");
    assert_eq!(read(&mut far_control, &critic).0, [format!("{replica} builder@{host}: missed")]);

    let owed_event = r#""event":"msg.fold.owed""#;
    let logs = far_log.logged_times_until(owed_event, 3, LINKING);
    assert_eq!(logs.iter().filter(|line| line.line.contains(owed_event)).count(), 3);
    fold.send(()).unwrap();
    let later_fold_group = next_fold();
    assert_ne!(first_fold_group, later_fold_group);

    cut(holding, &mut near_log, &mut far_log, 2);
    drop(later_fold);
    let _holding = link(&near, &far, &mut near_log, 3);
    for group in [pair.as_str(), "staff"] {
        until_some("the fold to be retried on the next link", || {
            who(&mut near_control, group).iter().any(|(name, _)| name == "tracer@far").then_some(())
        });
    }
}

/// A program reading the API of a daemon holding a replica sees the group under the name it has
/// here, kept on the machine it came from, whose identity this daemon does not know, and hears
/// the posts that reach the replica.
#[test]
fn a_replica_is_on_the_api_with_its_home_and_its_posts() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    join(&mut near_control, &named("builder"), "builder", "review");
    let there = join(&mut far_control, &named("critic"), "critic", "review");

    let mut program = far.api();
    let asked = program.subscribe(&[api::Topic::Messages]);
    let replica = asked.snapshot().groups.iter().find(|group| group.group == there).cloned();
    let home = replica.and_then(|group| group.home).expect("the replica, with its home");
    assert_eq!(
        (home.daemon.as_str(), home.machine.as_str()),
        ("", there.trim_start_matches("review@"))
    );

    expect(
        &mut near_control,
        post(&named("builder"), None, &[], "rebase first"),
        proto::Outcome::Done,
    );
    let logged = program.event_matching("the post reaching the replica", |event| {
        matches!(&event.event, Some(api::event::Event::Logged(logged)) if logged.group == there)
    });
    let Some(api::event::Event::Logged(logged)) = logged.event else { unreachable!() };
    let Some(api::entry::What::Post(posted)) = logged.entry.and_then(|entry| entry.what) else {
        panic!("a post");
    };
    assert_eq!(posted.body, "rebase first");
}

/// A program's post as the human to a group kept on the far daemon is kept there, with the
/// program beside its author, and asked for again under its id it is answered from there rather
/// than posted twice. With the link down it never leaves, which the program is told.
#[test]
fn a_programs_post_to_a_group_kept_on_the_far_daemon_is_kept_there_once() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    join(&mut far_control, &named("critic"), "critic", "plan");
    let here = join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
    assert!(here.starts_with("plan@"), "the near daemon holds the far one's plan: {here}");
    let client = api::Client { name: "lookout".to_string(), version: String::new() };
    let mut program = Api::connect_as(near.socket_path(), client);
    let asked = |id: &str| {
        zeno_harness::post(api::NewPost {
            operation: id.to_string(),
            group: here.clone(),
            body: "ship it".to_string(),
            ..api::NewPost::default()
        })
    };
    let kept_there = |control: &mut Control| {
        let log = Asked::Log(msg_request::Log { group: "plan".to_string(), ..Default::default() });
        let answered = expect(control, msg(&named("critic"), log), proto::Outcome::Done);
        let Some(Answer::Entries(entries)) = &msg_answer(&answered).answer else { panic!() };
        let entries = entries.groups.iter().flat_map(|group| &group.entries);
        entries
            .filter_map(|entry| match &entry.what {
                Some(msg_answer::entry::What::Post(message)) => message.via.clone(),
                _ => None,
            })
            .collect::<Vec<_>>()
    };

    let first = program.ask(asked("op-1"));
    assert_eq!(first.outcome(), api::Outcome::Done, "{:?}", first.answer);
    assert_eq!(first.posted().group, here);
    assert_eq!(kept_there(&mut far_control), ["lookout"]);
    let again = program.ask(asked("op-1"));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    crate::api_posting::assert_same_post_without_outcomes(&first, &again);
    assert_eq!(kept_there(&mut far_control), ["lookout"]);

    cut(holding, &mut near_log, &mut far_log, 1);
    let unsent = program.ask(asked("op-2"));
    assert_eq!(unsent.outcome(), api::Outcome::NotSent, "{:?}", unsent.answer);
    assert_eq!(kept_there(&mut far_control), ["lookout"]);
}

/// A program answering a question in a group kept on the far daemon, naming it as the human
/// would by its bare name and naming no addressee, answers whoever asked, as `zeno msg post
/// --answer` does: the near daemon finds the asker in its copy of the group.
#[test]
fn a_programs_answer_in_a_group_kept_far_away_goes_to_the_asker() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    join(&mut far_control, &named("critic"), "critic", "plan");
    join(&mut far_control, &named("builder"), "builder", "plan");
    let here = join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
    let question = Asked::Post(msg_request::Post {
        group: Some("plan".to_string()),
        to: vec!["@human".to_string()],
        body: "Ship it?".to_string(),
        options: vec!["Yes".to_string(), "No".to_string()],
        ..Default::default()
    });
    let asked = expect(&mut far_control, msg(&named("critic"), question), proto::Outcome::Done);
    let Some(Answer::Posted(asked)) = &msg_answer(&asked).answer else { panic!("{asked:?}") };
    until_some("the near daemon's copy to hold the question", || {
        let log = Asked::Log(msg_request::Log { group: here.clone(), ..Default::default() });
        let answered = expect(
            &mut near_control,
            msg(&msg_request::Caller::default(), log),
            proto::Outcome::Done,
        );
        let Some(Answer::Entries(entries)) = &msg_answer(&answered).answer else { panic!() };
        let mut entries = entries.groups.iter().flat_map(|group| &group.entries);
        entries.any(|entry| entry.number == asked.seq).then_some(())
    });

    let client = api::Client { name: "lookout".to_string(), version: String::new() };
    let mut program = Api::connect_as(near.socket_path(), client);
    let mut answer = |answer: &str| {
        program.ask(zeno_harness::post(api::NewPost {
            operation: "op-1".to_string(),
            group: "plan".to_string(),
            answering: Some(api::Answering { question: asked.seq, answer: answer.to_string() }),
            ..api::NewPost::default()
        }))
    };
    // Refused by the group's home, so the next try is the request as it is put right.
    let refused = answer("Maybe");
    assert_eq!(refused.refusal(), api::Refusal::Invalid, "{:?}", refused.answer);
    let answered = answer("Yes");
    assert_eq!(answered.outcome(), api::Outcome::Done, "{:?}", answered.answer);
    let log = Asked::Log(msg_request::Log { group: "plan".to_string(), ..Default::default() });
    let kept = expect(&mut far_control, msg(&named("critic"), log), proto::Outcome::Done);
    let Some(Answer::Entries(entries)) = &msg_answer(&kept).answer else { panic!() };
    let answer = entries
        .groups
        .iter()
        .flat_map(|group| &group.entries)
        .find(|entry| entry.number == answered.posted().number)
        .and_then(|entry| match &entry.what {
            Some(msg_answer::entry::What::Post(message)) => Some(message.clone()),
            _ => None,
        })
        .expect("the answer is kept at the group's home");
    assert_eq!(
        (answer.body.as_str(), answer.to.as_slice()),
        ("Answer: Yes", ["critic".to_string()].as_slice())
    );
}

/// On a machine whose human is homed on the one that dialed it, a program's acknowledgement is
/// carried to the human's home, where their place is kept, and a post to a group kept here is
/// posted here, where its operation id is kept. A post that would make a group is refused
/// rather than carried, since the human's groups are made at their home: carried, it would be
/// posted by a daemon this one keeps no record of sending it to, so a retry after the human's
/// home moved could post it twice.
#[test]
fn on_the_dialed_machine_a_programs_ack_is_carried_home_and_a_new_pair_is_refused() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    let person = msg_request::Caller::default();
    join(&mut far_control, &named("critic"), "critic", "review");
    join(&mut far_control, &named("builder"), "builder", "other");
    assert_eq!(join(&mut far_control, &person, "@human", "review"), "review@far");
    let asked = expect(
        &mut far_control,
        post(&named("critic"), None, &["@human"], "a question"),
        proto::Outcome::Done,
    );
    let Some(Answer::Posted(posted)) = &msg_answer(&asked).answer else { panic!("{asked:?}") };
    let waiting = |control: &mut Control| {
        let held = snapshot(control);
        held.human.iter().find(|notice| notice.group == "review@far").map(|notice| notice.count)
    };
    assert_eq!(waiting(&mut near_control), Some(1));

    let client = api::Client { name: "lookout".to_string(), version: String::new() };
    let mut program = Api::connect_as(far.socket_path(), client);
    let moved = program.ask(ack("review", posted.seq));
    assert_eq!(moved.outcome(), api::Outcome::Done, "{:?}", moved.answer);
    assert_eq!(waiting(&mut near_control), Some(0), "the place moved where the human is homed");

    let to_group = |id: &str, group: &str, to: &[&str]| {
        zeno_harness::post(api::NewPost {
            operation: id.to_string(),
            group: group.to_string(),
            to: to.iter().map(ToString::to_string).collect(),
            body: "ship it".to_string(),
            ..api::NewPost::default()
        })
    };
    let here = program.ask(to_group("op-1", "review", &[]));
    assert_eq!(here.outcome(), api::Outcome::Done, "{:?}", here.answer);
    let refused = program.ask(to_group("op-2", "", &["builder"]));
    assert_eq!(
        (refused.outcome(), refused.refusal()),
        (api::Outcome::Refused, api::Refusal::Unsupported),
        "{:?}",
        refused.answer
    );
}

/// A question asked of the human and a member on the far daemon is answered by that member: the
/// near daemon's windows are told it is answered, so the desk's banner stops asking it, though
/// the answer rings nobody here and nothing was read.
#[test]
fn a_question_answered_from_the_far_daemon_is_told_to_the_near_windows() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);
    let person = msg_request::Caller::default();
    join(&mut near_control, &person, "@human", "plan");
    join(&mut near_control, &named("a"), "a", "plan");
    let there = join(&mut far_control, &named("b"), "b", "plan");
    let mut window = near.connect();
    expect(&mut window, attending_request(), proto::Outcome::Done);

    let question = Asked::Post(msg_request::Post {
        group: Some("plan".to_string()),
        to: vec!["@human".to_string(), "b@far".to_string()],
        body: "ship it?".to_string(),
        options: vec!["Yes".to_string(), "No".to_string()],
        ..Default::default()
    });
    let asked = expect(&mut near_control, msg(&named("a"), question), proto::Outcome::Done);
    let Some(Answer::Posted(posted)) = &msg_answer(&asked).answer else { panic!("{asked:?}") };
    let read = Asked::Read(msg_request::Read { group: Some(there.clone()), ..Default::default() });
    expect(&mut far_control, msg(&named("b"), read), proto::Outcome::Done);
    // Addressed to its asker alone, as a reply is, so it rings nobody on the near daemon.
    let near_machine = there.trim_start_matches("plan@").to_string();
    let answer = Asked::Post(msg_request::Post {
        group: Some(there),
        to: vec![format!("a@{near_machine}")],
        body: "Answer: Yes".to_string(),
        answering: Some(msg_request::Answering { question: posted.seq, answer: "Yes".to_string() }),
        ..Default::default()
    });
    let answered = far_control.ask(msg(&named("b"), answer));
    assert_eq!(answered.outcome(), proto::Outcome::Done, "{}", answered.answer.reason);

    let told = until_some("the windows to be told it is answered", || {
        match window.next_message(LINKING)? {
            proto::control_message::Message::Event(proto::Event {
                event: Some(proto::event::Event::HumanNotice(notice)),
                ..
            }) if !notice.answered.is_empty() => Some(notice),
            _ => None,
        }
    });
    assert_eq!((told.group.as_str(), told.answered), ("plan", vec![posted.seq]));
}

const HOLDINGS_MANIFEST: &str = "name = \"holdings\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";

/// Writes down what `zeno.holding()` answers, as `member:wake:stale` each, whenever a holding
/// changes.
const HOLDINGS_INIT: &str = r#"
zeno.on("msg.holding", function()
  local now = {}
  for _, each in ipairs(zeno.holding()) do
    now[#now + 1] = each.member .. ":" .. each.wake .. ":" .. tostring(each.stale)
  end
  zeno.store:set("now", now)
  zeno.store:set("changes", (zeno.store:get("changes") or 0) + 1)
end)
"#;

/// What the near daemon's plugin last read of `zeno.holding()`, once `check` holds of it.
fn near_holding(near: &Daemon, what: &str, check: impl Fn(&[String]) -> bool) -> Vec<String> {
    let saved = saved_when(near, "holdings", what, |saved| {
        let now: Vec<String> =
            serde_json::from_value(saved["global"]["now"].clone()).unwrap_or_default();
        saved["global"]["changes"].is_number() && check(&now)
    });
    serde_json::from_value(saved["global"]["now"].clone()).unwrap_or_default()
}

/// A plugin on the near machine reads what a member on the far one holds unread in a group kept
/// near, as the far daemon works it out: named as the near machine names it, stale while the
/// link is down, sent again whole once it is back, and gone once the member reads.
#[test]
fn a_plugin_reads_what_a_member_on_the_linked_machine_holds_in_a_group_kept_here() {
    let files: &[(&str, &str)] = &[("plugin.toml", HOLDINGS_MANIFEST), ("init.lua", HOLDINGS_INIT)];
    let near =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("holdings", files)]);
    let far = Daemon::start_detecting();
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    far.set_agent_state("p1", proto::AgentState::Working);
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);

    assert_eq!(join(&mut near_control, &named("integrator"), "integrator", "crew"), "crew");
    let asked = Asked::Join(msg_request::Join { name: None, group: Some("crew".to_string()) });
    expect(&mut far_control, msg(&in_pane("p1"), asked), proto::Outcome::Done);
    // Held for the agent to be idle, so its wake stays pending through the cut and back.
    let brief = Asked::Post(msg_request::Post {
        group: Some("crew".to_string()),
        body: "a brief".to_string(),
        delivery: proto::Delivery::WhenIdle.into(),
        ..Default::default()
    });
    expect(&mut near_control, msg(&named("integrator"), brief), proto::Outcome::Done);
    let held = near_holding(&near, "the far member's holding", |now| {
        now.len() == 1 && now[0].ends_with("@far:pending:false")
    });
    let member = held[0].trim_end_matches(":pending:false").to_string();

    cut(holding, &mut near_log, &mut far_log, 1);
    near_holding(&near, "the far member's holding to go stale", |now| {
        now == [format!("{member}:pending:true")]
    });

    let _holding = link(&near, &far, &mut near_log, 2);
    near_holding(&near, "the far member's holding sent again", |now| {
        now == [format!("{member}:pending:false")]
    });

    let asked = Asked::Read(msg_request::Read { group: None, ..Default::default() });
    expect(&mut far_control, msg(&in_pane("p1"), asked), proto::Outcome::Done);
    near_holding(&near, "the read to end the far member's holding", <[String]>::is_empty);
}

/// Writes down how long ago, by this daemon's clock, each closed holding's pane closed, and the
/// callsign it had.
const CLOSES_INIT: &str = r#"
zeno.on("msg.holding", function()
  for _, each in ipairs(zeno.holding()) do
    if each.closed then
      zeno.store:set("closed_ms_ago", zeno.now_ms() - each.closed.at_ms)
      zeno.store:set("closed_callsign", each.closed.callsign)
    end
  end
end)
"#;

/// The far machine stamps the close of its member's pane on its own clock, an hour behind the
/// near one's here. The near daemon places it on its own, so a plugin judging how long ago the
/// pane closed reads moments, not an hour. It also reads the callsign the pane had, as this
/// machine writes it.
#[test]
fn a_pane_closed_on_a_machine_whose_clock_is_an_hour_off_reads_as_closed_just_now() {
    let files: &[(&str, &str)] = &[
        ("plugin.toml", "name = \"closes\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        ("init.lua", CLOSES_INIT),
    ];
    let near =
        Daemon::start_held_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("closes", files)]);
    near.advance(Duration::from_hours(1));
    let far = Daemon::start_detecting();
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    make(&mut far_control, create("p1", in_new_tab("t1")));
    far.run_agent("p1");
    far.set_agent_state("p1", proto::AgentState::Working);
    let mut near_log = following(&near);
    let _holding = link(&near, &far, &mut near_log, 1);

    assert_eq!(join(&mut near_control, &named("integrator"), "integrator", "crew"), "crew");
    let asked = Asked::Join(msg_request::Join { name: None, group: Some("crew".to_string()) });
    expect(&mut far_control, msg(&in_pane("p1"), asked), proto::Outcome::Done);
    let brief = Asked::Post(msg_request::Post {
        group: Some("crew".to_string()),
        body: "a brief".to_string(),
        delivery: proto::Delivery::WhenIdle.into(),
        ..Default::default()
    });
    expect(&mut near_control, msg(&named("integrator"), brief), proto::Outcome::Done);
    let called = callsign(&mut far_control, "p1");
    expect(&mut far_control, close_request("p1"), proto::Outcome::Done);

    let saved = closed_as_read_on(&near);
    let ago_ms = saved["closed_ms_ago"].as_i64().unwrap();
    assert!((0..60_000).contains(&ago_ms), "closed {ago_ms} ms ago by this daemon's clock");
    assert_eq!(saved["closed_callsign"], format!("{called}@far"));
}

/// What the plugin in [`CLOSES_INIT`] saved on `daemon`, whose clock is held, once it has read of
/// a pane that closed. A plugin's store is saved once it has stood a moment by that clock, so it
/// is moved on a second at a time.
fn closed_as_read_on(daemon: &Daemon) -> serde_json::Value {
    (0..30)
        .find_map(|_| {
            daemon.advance(Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(500));
            crate::plugins::state_files(daemon, "closes").into_iter().find_map(|file| {
                let saved: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
                saved["global"]["closed_ms_ago"].is_i64().then(|| saved["global"].clone())
            })
        })
        .expect("the member's close reaches the plugin")
}

/// An agent that joined under a name of its own is still in a pane with a callsign, which is
/// what the pane is found by. A plugin reads it once the pane has closed, here and from the
/// machine a group is kept on.
#[test]
fn a_closed_pane_keeps_its_callsign_when_its_agent_joined_under_another_name() {
    let files: &[(&str, &str)] = &[
        ("plugin.toml", "name = \"closes\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        ("init.lua", CLOSES_INIT),
    ];
    let start =
        || Daemon::start_held_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("closes", files)]);
    let brief = || {
        Asked::Post(msg_request::Post {
            group: Some("crew".to_string()),
            body: "a brief".to_string(),
            delivery: proto::Delivery::WhenIdle.into(),
            ..Default::default()
        })
    };
    for linked in [false, true] {
        let near = start();
        let far = linked.then(Daemon::start_detecting);
        let holder = far.as_ref().unwrap_or(&near);
        let (mut near_control, mut control) = (near.connect(), holder.connect());
        make(&mut control, create("p1", in_new_tab("t1")));
        holder.run_agent("p1");
        holder.set_agent_state("p1", proto::AgentState::Working);
        let _holding = far.as_ref().map(|far| link(&near, far, &mut following(&near), 1));

        join(&mut near_control, &named("integrator"), "integrator", "crew");
        join(&mut control, &in_pane("p1"), "builder", "crew");
        expect(&mut near_control, msg(&named("integrator"), brief()), proto::Outcome::Done);
        let called = callsign(&mut control, "p1");
        expect(&mut control, close_request("p1"), proto::Outcome::Done);

        let expected = if linked { format!("{called}@far") } else { called };
        assert_eq!(closed_as_read_on(&near)["closed_callsign"], expected, "linked: {linked}");
    }
}

/// A program's post to a group kept on the far daemon, guarded on a pane here, with its group's
/// two members and the program's connection.
struct SentPost {
    near: Daemon,
    far: Daemon,
    near_log: Control,
    far_control: Control,
    /// The request holding the link up, while it is.
    holding: Option<Control>,
    group: String,
    program: Api,
}

impl SentPost {
    /// Posts once, while the guard holds, and sees it posted there.
    fn sent() -> SentPost {
        let (near, far) = (Daemon::start_detecting(), daemon());
        let (mut near_control, mut far_control) = (near.connect(), far.connect());
        let mut near_log = following(&near);
        let holding = link(&near, &far, &mut near_log, 1);
        make(&mut near_control, create("p1", in_new_tab("t1")));
        join(&mut far_control, &named("critic"), "critic", "plan");
        let group = join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
        let client = api::Client { name: "lookout".to_string(), version: String::new() };
        let program = Api::connect_as(near.socket_path(), client);
        let holding = Some(holding);
        let mut sent = SentPost { near, far, near_log, far_control, holding, group, program };
        let first = sent.post();
        assert_eq!(first.outcome(), api::Outcome::Done, "{:?}", first.answer);
        assert_eq!(sent.posts_there(), 1);
        sent
    }

    /// The post, guarded on no agent running in p1.
    fn post(&mut self) -> ApiAsked {
        self.program.ask(zeno_harness::post(api::NewPost {
            operation: "op-1".to_string(),
            group: self.group.clone(),
            body: "ship it".to_string(),
            about: "p1".to_string(),
            expect: Some(api::Expect { absent: vec!["harness".to_string()], ..Default::default() }),
            ..api::NewPost::default()
        }))
    }

    fn posts_there(&mut self) -> usize {
        self.messages_there().len()
    }

    fn messages_there(&mut self) -> Vec<msg_answer::Message> {
        let log = Asked::Log(msg_request::Log { group: "plan".to_string(), ..Default::default() });
        let answered =
            expect(&mut self.far_control, msg(&named("critic"), log), proto::Outcome::Done);
        let Some(Answer::Entries(entries)) = &msg_answer(&answered).answer else { panic!() };
        let entries = entries.groups.iter().flat_map(|group| &group.entries);
        entries
            .filter_map(|entry| match &entry.what {
                Some(msg_answer::entry::What::Post(message)) => Some(message.clone()),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn a_post_about_a_pane_says_so_in_a_group_kept_elsewhere() {
    let mut sent = SentPost::sent();
    assert_eq!(sent.messages_there()[0].about_pane.as_deref(), Some("p1"));
}

/// A post sent to a group kept on the far daemon, repeated after its guard on a pane here stopped
/// holding, is answered with the first post.
#[test]
fn a_sent_posts_repeat_whose_guard_now_fails_is_answered_with_the_first_post() {
    let mut sent = SentPost::sent();
    exec_agent(&sent.near, "p1");

    let again = sent.post();
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(again.posted().group, sent.group);
    assert_eq!(sent.posts_there(), 1);
}

/// The same holds after the daemon that was asked is killed and started again between the post
/// and its repeat: it keeps where it sent the post, and the home keeps the post's operation in its
/// log.
#[test]
fn a_sent_posts_repeat_after_a_restart_is_answered_with_the_first_post() {
    let mut sent = SentPost::sent();
    let holding = sent.holding.take().expect("the link is up");
    cut(holding, &mut sent.near_log, &mut following(&sent.far), 1);
    crate::persistence::until_saved(&sent.near, "\"p1\"");
    sent.near.kill();
    sent.near.restart();
    let mut control = sent.near.connect();
    until(
        "p1 to be restored",
        || {
            let asked = control.ask(snapshot_request());
            matches!(asked.answer.detail, Some(proto::answer::Detail::Snapshot(snapshot))
                if snapshot.panes.iter().any(|pane| pane.pane == "p1"))
        },
        (),
    );
    until_text(&mut control, "p1", "$");
    sent.near_log = following(&sent.near);
    sent.holding = Some(link(&sent.near, &sent.far, &mut sent.near_log, 1));
    sent.program = Api::connect_as(
        sent.near.socket_path(),
        api::Client { name: "lookout".to_string(), version: String::new() },
    );
    exec_agent(&sent.near, "p1");

    let again = sent.post();
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(sent.posts_there(), 1);
}

/// A repeat of a post that was made is answered from the daemon that was asked, with the home out of
/// reach.
#[test]
fn a_sent_posts_repeat_is_answered_with_its_home_out_of_reach() {
    let mut sent = SentPost::sent();
    exec_agent(&sent.near, "p1");
    let holding = sent.holding.take().expect("the link is up");
    cut(holding, &mut sent.near_log, &mut following(&sent.far), 1);

    let again = sent.post();
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(again.posted().group, sent.group);
    assert_eq!(sent.posts_there(), 1);
}

/// A post whose answer was lost with the link is UNKNOWN, and a repeat once the link is back is
/// answered with it.
#[test]
fn a_post_whose_answer_was_lost_is_posted_once_however_it_is_repeated() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (held, holds) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(HoldPeerFrame {
            matches: |frame| {
                is_reply(frame, |reply| matches!(reply, proto::peer_reply::Reply::Posted(_)))
            },
            held,
            releases: std::sync::Mutex::new([released].into()),
        }),
    );
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
    join(&mut far_control, &named("critic"), "critic", "plan");
    let group = join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
    let client = api::Client { name: "lookout".to_string(), version: String::new() };
    let asked = api::NewPost {
        operation: "op-1".to_string(),
        group: group.clone(),
        body: "ship it".to_string(),
        ..api::NewPost::default()
    };
    let asking = {
        let (socket, client, asked) = (near.socket_path().to_path_buf(), client, asked.clone());
        std::thread::spawn(move || {
            let mut program = Api::connect_as(&socket, client);
            let first = program.ask(zeno_harness::post(asked));
            (program, first)
        })
    };
    holds.recv_timeout(LINKING).expect("the far daemon answered the post");
    cut(holding, &mut near_log, &mut far_log, 1);
    drop(release);
    let (mut program, first) = asking.join().unwrap();
    assert_eq!(first.outcome(), api::Outcome::Unknown, "{:?}", first.answer);

    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 2);
    let again = program.ask(zeno_harness::post(asked));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(again.posted().group, group);
    let log = Asked::Log(msg_request::Log { group: "plan".to_string(), ..Default::default() });
    let logged = expect(&mut far_control, msg(&named("critic"), log), proto::Outcome::Done);
    assert_eq!(messages_of(&logged).len(), 1, "{:?}", messages_of(&logged));
}

/// A post its home made, whose answer was lost with the link, reads as made once the link is back.
/// Cancelled meanwhile, it is not sent again, so only the read asks its home.
#[test]
fn reading_a_lost_posts_operation_finds_it_at_its_home() {
    use crate::verbs::{cancel, operation_standing, read_operation};

    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (held, holds) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(HoldPeerFrame {
            matches: |frame| {
                is_reply(frame, |reply| matches!(reply, proto::peer_reply::Reply::Posted(_)))
            },
            held,
            releases: std::sync::Mutex::new([released].into()),
        }),
    );
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
    join(&mut far_control, &named("critic"), "critic", "plan");
    let group = join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
    let asked = api::NewPost {
        operation: "op-1".to_string(),
        group: group.clone(),
        body: "ship it".to_string(),
        ..api::NewPost::default()
    };
    let asking = {
        let (mut program, asked) = (near.api(), asked.clone());
        std::thread::spawn(move || {
            let first = program.ask(zeno_harness::post(asked));
            (program, first)
        })
    };
    holds.recv_timeout(LINKING).expect("the far daemon answered the post");
    cut(holding, &mut near_log, &mut far_log, 1);
    drop(release);
    let (mut program, first) = asking.join().unwrap();
    assert_eq!(first.outcome(), api::Outcome::Unknown, "{:?}", first.answer);
    program.ask(cancel("op-1"));
    let read = program.ask(read_operation("op-1"));
    assert_eq!(operation_standing(&read).standing(), api::Standing::Started, "{:?}", read.answer);

    let _holding = link_at(&near, far.socket_path(), &mut near_log, 2);
    let read = program.ask(read_operation("op-1"));
    let standing = operation_standing(&read);
    assert_eq!(standing.standing(), api::Standing::Done, "{standing:?}");
    let record = standing.record.as_ref().expect("a record");
    assert_eq!(record.standing(), api::Standing::Done, "{standing:?}");

    let log = Asked::Log(msg_request::Log { group: "plan".to_string(), ..Default::default() });
    let logged = expect(&mut far_control, msg(&named("critic"), log), proto::Outcome::Done);
    assert_eq!(messages_of(&logged).len(), 1, "{:?}", messages_of(&logged));
    let again = program.ask(zeno_harness::post(asked));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(again.posted().group, group);
}

/// A post that never reached its group's home, cancelled while nobody knows that, is not sent when
/// the link is back.
#[test]
fn a_lost_post_cancelled_before_the_link_returns_is_never_posted() {
    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(CutAtPost::default()),
    );
    let mut near_log = following(&near);
    let _cut = link_at(&near, relay.socket_path(), &mut near_log, 1);
    join(&mut far_control, &named("critic"), "critic", "plan");
    let group = join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
    let mut program = near.api();
    let posting = |body: &str| {
        zeno_harness::post(api::NewPost {
            operation: body.to_string(),
            group: group.clone(),
            body: body.to_string(),
            ..api::NewPost::default()
        })
    };
    let lost = program.ask(posting("lost"));
    assert_eq!(lost.outcome(), api::Outcome::Unknown, "{:?}", lost.answer);
    program.ask(api::request::Request::Api(api::ApiRequest {
        request: Some(api::api_request::Request::Cancel(api::CancelOperation {
            operation: "lost".to_string(),
        })),
    }));

    let _holding = link_at(&near, far.socket_path(), &mut near_log, 2);
    let later = until_some("a later post to be made", || {
        let later = program.ask(posting("later"));
        (later.outcome() != api::Outcome::NotSent).then_some(later)
    });
    assert_eq!(later.outcome(), api::Outcome::Done, "{:?}", later.answer);
    let read = program.ask(crate::verbs::read_operation("lost"));
    let standing = crate::verbs::operation_standing(&read).standing();
    assert_eq!(standing, api::Standing::Started, "its home does not have it");
    let log = Asked::Log(msg_request::Log { group: "plan".to_string(), ..Default::default() });
    let logged = expect(&mut far_control, msg(&named("critic"), log), proto::Outcome::Done);
    assert_eq!(messages_of(&logged).len(), 1, "{:?}", messages_of(&logged));
}

/// The machine that runs the pane a program's post is about checks the post's guards on it, and
/// the daemon asked posts. One whose daemon is too old to be asked has the guards refused.
#[test]
fn a_programs_post_is_guarded_on_a_linked_machines_pane() {
    let (near, far) = (daemon(), Daemon::start_detecting());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link(&near, &far, &mut near_log, 1);
    make(&mut far_control, create("f1", in_new_tab("t1")));
    far.run_agent("f1");
    let mut program = near.api();
    until_some("the near daemon to read f1", || {
        (program.ask(read_pane("f1", None)).outcome() == api::Outcome::Done).then_some(())
    });
    join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
    join(&mut near_control, &named("critic"), "critic", "plan");
    let mut ask = |operation: &str, absent: &[&str], unless: &[&str]| {
        let absent: Vec<String> = absent.iter().map(ToString::to_string).collect();
        program.ask(zeno_harness::post(api::NewPost {
            operation: operation.to_string(),
            group: "plan".to_string(),
            body: operation.to_string(),
            about: "f1".to_string(),
            expect: (!absent.is_empty()).then(|| api::Expect { absent, ..Default::default() }),
            unless: unless.iter().map(ToString::to_string).collect(),
            ..api::NewPost::default()
        }))
    };
    assert_eq!(ask("plain", &[], &[]).outcome(), api::Outcome::Done);
    let holds = ask("holds", &["session"], &["pending", "holding"]);
    assert_eq!(holds.outcome(), api::Outcome::Done, "{:?}", holds.answer);
    let fails = ask("fails", &["harness"], &[]);
    assert_eq!(
        (fails.outcome(), fails.answer.reason.as_str()),
        (api::Outcome::Refused, "guard harness")
    );

    cut(holding, &mut near_log, &mut far_log, 1);
    let cut_off = ask("cut-off", &["session"], &[]);
    assert_eq!(cut_off.outcome(), api::Outcome::NotSent, "{:?}", cut_off.answer);

    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(OldPostOutcomes),
    );
    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 2);
    let too_old = ask("too-old", &["session"], &[]);
    assert_eq!(
        (too_old.outcome(), too_old.refusal()),
        (api::Outcome::Refused, api::Refusal::Invalid),
        "{:?}",
        too_old.answer
    );
    let log = Asked::Log(msg_request::Log { group: "plan".to_string(), ..Default::default() });
    let logged = expect(&mut near_control, msg(&named("critic"), log), proto::Outcome::Done);
    assert_eq!(messages_of(&logged).len(), 2, "{:?}", messages_of(&logged));
}

/// A short `give_up_after_ms` sets the post operation's deadline: when its answer is lost on a cut
/// link, the binding ends `unknown no_answer` once the deadline passes instead of staying in
/// flight for the 10-minute default, and a repeat after relinking settles as ALREADY_SO with one
/// post.
#[test]
fn a_short_give_up_after_ms_ends_a_lost_posts_operation_after_its_deadline() {
    use crate::verbs::{operation_standing, read_operation};

    let (near, far) = (daemon(), daemon());
    let (mut near_control, mut far_control) = (near.connect(), far.connect());
    let (held, holds) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let relay = zeno_harness::Relay::start(
        far.root(),
        far.socket_path(),
        std::sync::Arc::new(HoldPeerFrame {
            matches: |frame| {
                is_reply(frame, |reply| matches!(reply, proto::peer_reply::Reply::Posted(_)))
            },
            held,
            releases: std::sync::Mutex::new([released].into()),
        }),
    );
    let (mut near_log, mut far_log) = (following(&near), following(&far));
    let holding = link_at(&near, relay.socket_path(), &mut near_log, 1);
    join(&mut far_control, &named("critic"), "critic", "plan");
    let group = join(&mut near_control, &msg_request::Caller::default(), "@human", "plan");
    let client = api::Client { name: "lookout".to_string(), version: String::new() };
    let asked = api::NewPost {
        operation: "op-short".to_string(),
        group: group.clone(),
        body: "ship it".to_string(),
        give_up_after_ms: 400,
        ..api::NewPost::default()
    };
    let asking = {
        let (socket, client, asked) = (near.socket_path().to_path_buf(), client, asked.clone());
        std::thread::spawn(move || {
            let mut program = Api::connect_as(&socket, client);
            let first = program.ask(zeno_harness::post(asked));
            (program, first)
        })
    };
    holds.recv_timeout(LINKING).expect("the far daemon answered the post");
    cut(holding, &mut near_log, &mut far_log, 1);
    drop(release);
    let (mut program, first) = asking.join().unwrap();
    assert_eq!(first.outcome(), api::Outcome::Unknown, "{:?}", first.answer);

    until_some("the short deadline to end the binding with unknown no_answer", || {
        let read = program.ask(read_operation("op-short"));
        let standing = operation_standing(&read);
        let ending = standing.ending.as_ref()?;
        (standing.standing() == api::Standing::Unknown
            && ending.outcome == "unknown"
            && ending.reason == "no_answer")
            .then_some(())
    });

    let _holding = link_at(&near, relay.socket_path(), &mut near_log, 2);
    let again = program.ask(zeno_harness::post(api::NewPost { give_up_after_ms: 0, ..asked }));
    assert_eq!(again.outcome(), api::Outcome::AlreadySo, "{:?}", again.answer);
    assert_eq!(again.posted().group, group);
    let log = Asked::Log(msg_request::Log { group: "plan".to_string(), ..Default::default() });
    let logged = expect(&mut far_control, msg(&named("critic"), log), proto::Outcome::Done);
    assert_eq!(messages_of(&logged).len(), 1, "{:?}", messages_of(&logged));
}
