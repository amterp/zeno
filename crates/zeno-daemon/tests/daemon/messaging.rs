//! Messages between agents through a real daemon: the `msg` requests, the store beside the
//! socket, and the wake socket a Claude session is woken through - stood in for by a socket in the
//! test that reads what it is sent, as `docs/observations/claude-code-2.1.283.md` records Claude
//! Code's own reading one line per message and saying nothing back.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;

use crate::support::*;
use proto::msg_answer::{self, Answer};
use proto::msg_request::{self, Request as Asked};
use proto::request::Service;
use proto::session_request;
use zeno_core::callsigns::CALLSIGNS;
use zeno_harness::Layout;

/// A Claude session's wake socket, as far as the daemon can tell.
struct WakeSocket {
    path: PathBuf,
    listener: UnixListener,
}

impl WakeSocket {
    fn bind(daemon: &Daemon, name: &str) -> WakeSocket {
        let path = daemon.root().join(format!("{name}.wake_socket.sock"));
        let listener = UnixListener::bind(&path).expect("the scratch root takes a socket");
        listener.set_nonblocking(true).expect("a socket need not block");
        WakeSocket { path, listener }
    }

    fn caller(&self) -> msg_request::Caller {
        self.caller_running("claude")
    }

    /// The caller, as a session of the harness with id `harness`: none said when empty.
    fn caller_running(&self, harness: &str) -> msg_request::Caller {
        let inode = std::fs::metadata(&self.path).expect("the socket exists").ino();
        msg_request::Caller {
            wake_socket: Some(msg_request::Inbox {
                socket: self.path.display().to_string(),
                inode,
                harness: harness.to_string(),
                variable: String::new(),
                wake: String::new(),
            }),
            ..msg_request::Caller::default()
        }
    }

    /// Every line of the next connection the daemon writes on, past those it only opens to see
    /// whether the session is there.
    fn next_wake(&self) -> Vec<serde_json::Value> {
        until_some("the daemon to wake the session", || {
            let (connection, _) = self.listener.accept().ok()?;
            connection.set_nonblocking(false).expect("a connection may block");
            // Refused by macOS once the daemon has closed its end, when no read would wait.
            let _ = connection.set_read_timeout(Some(zeno_harness::PATIENCE));
            let lines: Vec<serde_json::Value> = BufReader::new(connection)
                .lines()
                .map(|line| serde_json::from_str(&line.expect("a line")).expect("a JSON line"))
                .collect();
            (!lines.is_empty()).then_some(lines)
        })
    }
}

pub(crate) fn named(name: &str) -> msg_request::Caller {
    msg_request::Caller { as_name: Some(name.to_string()), ..msg_request::Caller::default() }
}

fn msg(caller: &msg_request::Caller, asked: Asked) -> Service {
    Service::Msg(proto::MsgRequest { caller: Some(caller.clone()), request: Some(asked) })
}

#[track_caller]
pub(crate) fn join(control: &mut Control, caller: &msg_request::Caller, name: &str, group: &str) {
    assert!(!CALLSIGNS.contains(&name), "fixture name {name:?} can be drawn as a pane callsign");
    let asked = Asked::Join(msg_request::Join {
        name: Some(name.to_string()),
        group: Some(group.to_string()),
    });
    expect(control, msg(caller, asked), proto::Outcome::Done);
}

pub(crate) fn post(caller: &msg_request::Caller, body: &str) -> Service {
    let asked = Asked::Post(msg_request::Post { body: body.to_string(), ..Default::default() });
    msg(caller, asked)
}

fn msg_answer(asked: &zeno_harness::Asked) -> &proto::MsgAnswer {
    match &asked.answer.detail {
        Some(proto::answer::Detail::Msg(answer)) => answer,
        other => panic!("a msg request answered with {other:?}: {}", asked.answer.reason),
    }
}

fn reached(asked: &zeno_harness::Asked) -> Vec<(String, msg_answer::Reach)> {
    match &msg_answer(asked).answer {
        Some(Answer::Posted(posted)) => {
            posted.reached.iter().map(|reached| (reached.name.clone(), reached.reach())).collect()
        }
        other => panic!("a post answered with {other:?}"),
    }
}

/// The messages among a read's or a log's entries, as `author: body`.
pub(crate) fn messages(asked: &zeno_harness::Asked) -> Vec<String> {
    let Some(Answer::Entries(entries)) = &msg_answer(asked).answer else {
        panic!("expected entries, got {:?}", msg_answer(asked));
    };
    entries
        .groups
        .iter()
        .flat_map(|group| &group.entries)
        .filter_map(|entry| match &entry.what {
            Some(msg_answer::entry::What::Post(message)) => {
                Some(format!("{}: {}", message.author, message.body))
            }
            _ => None,
        })
        .collect()
}

pub(crate) fn read(caller: &msg_request::Caller) -> Service {
    msg(caller, Asked::Read(msg_request::Read { group: None, ..Default::default() }))
}

fn log_of(group: &str) -> Service {
    msg(
        &named("reader"),
        Asked::Log(msg_request::Log {
            group: group.to_string(),
            since: 0,
            follow: false,
            ..Default::default()
        }),
    )
}

#[test]
fn lua_group_defaults_apply_only_to_new_groups_without_an_explicit_policy() {
    let files: &[(&str, &str)] = &[
        ("plugin.toml", "name = \"conversation\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        (
            "init.lua",
            r#"zeno.group_defaults{
                default = { delivery = "when_idle" },
                named = { Review = { may_override = {"owner"} } },
            }"#,
        ),
    ];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("conversation", files)]);
    let mut control = daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::ListPlugins(session_request::ListPlugins {})),
        proto::Outcome::Done,
    );
    let creator = named("owner");
    let make_group = |group: &str, policy| {
        msg(
            &creator,
            Asked::GroupNew(msg_request::GroupNew {
                group: group.into(),
                policy,
                paused: false,
                ..Default::default()
            }),
        )
    };
    expect(&mut control, make_group("review", None), proto::Outcome::Done);
    expect(&mut control, make_group("ordinary", None), proto::Outcome::Done);
    let explicit = msg_request::Policy {
        membership: vec!["*".into()],
        delivery: Some(proto::Delivery::Now.into()),
        ..Default::default()
    };
    expect(&mut control, make_group("explicit", Some(explicit)), proto::Outcome::Done);

    expect(
        &mut control,
        session(session_request::Request::DisablePlugin(session_request::DisablePlugin {
            name: "conversation".into(),
            all_user: false,
        })),
        proto::Outcome::Done,
    );
    expect(&mut control, make_group("after", None), proto::Outcome::Done);
    let groups = expect(
        &mut control,
        msg(&creator, Asked::Groups(msg_request::Groups {})),
        proto::Outcome::Done,
    );
    let Some(Answer::Groups(groups)) = &msg_answer(&groups).answer else { panic!("{groups:?}") };
    let policy = |name| {
        groups.groups.iter().find(|group| group.group == name).unwrap().policy.as_ref().unwrap()
    };
    assert_eq!(policy("review").may_override.as_ref().unwrap().names, ["owner"]);
    assert_eq!(policy("ordinary").delivery(), proto::Delivery::WhenIdle);
    assert_eq!(policy("explicit").delivery(), proto::Delivery::Now);
    assert_eq!(policy("after").delivery(), proto::Delivery::Now);
}

/// A failed handoff reads the messaging store back, and the plugins, which go on running, declare
/// their defaults for new groups only once.
#[test]
fn lua_group_defaults_outlast_a_failed_handoff() {
    let files: &[(&str, &str)] = &[
        ("plugin.toml", "name = \"conversation\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        ("init.lua", r#"zeno.group_defaults{ default = { delivery = "when_idle" } }"#),
    ];
    let mut daemon = Daemon::start_with_plugins_and_environment(
        env!("CARGO_BIN_EXE_zeno-daemon"),
        &[("conversation", files)],
        &[("ZENO_DAEMON_HANDOFF_FAULT", "exit-before-ready")],
    );
    let mut control = daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::ListPlugins(session_request::ListPlugins {})),
        proto::Outcome::Done,
    );
    drop(control);
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);

    let mut control = daemon.connect();
    let creator = named("owner");
    let made = msg(
        &creator,
        Asked::GroupNew(msg_request::GroupNew {
            group: "after".into(),
            policy: None,
            paused: false,
            ..Default::default()
        }),
    );
    expect(&mut control, made, proto::Outcome::Done);
    let groups = expect(
        &mut control,
        msg(&creator, Asked::Groups(msg_request::Groups {})),
        proto::Outcome::Done,
    );
    let Some(Answer::Groups(groups)) = &msg_answer(&groups).answer else { panic!("{groups:?}") };
    let after = groups.groups.iter().find(|group| group.group == "after").unwrap();
    assert_eq!(after.policy.as_ref().unwrap().delivery(), proto::Delivery::WhenIdle);
}

#[test]
fn a_post_refused_by_lua_group_defaults_does_not_make_the_group() {
    let files: &[(&str, &str)] = &[
        ("plugin.toml", "name = \"conversation\"\nversion = \"1.0.0\"\napi = \"0.3\"\n"),
        ("init.lua", "zeno.group_defaults{ default = { allow = {} } }"),
    ];
    let daemon =
        Daemon::start_with_plugins(env!("CARGO_BIN_EXE_zeno-daemon"), &[("conversation", files)]);
    let mut control = daemon.connect();
    expect(
        &mut control,
        session(session_request::Request::ListPlugins(session_request::ListPlugins {})),
        proto::Outcome::Done,
    );
    let (sender, recipient) = (named("sender"), named("recipient"));
    for (caller, name) in [(&sender, "sender"), (&recipient, "recipient")] {
        expect(
            &mut control,
            msg(caller, Asked::Join(msg_request::Join { name: Some(name.into()), group: None })),
            proto::Outcome::Done,
        );
    }
    let refused = expect(
        &mut control,
        msg(
            &sender,
            Asked::Post(msg_request::Post {
                to: vec!["recipient".into()],
                body: "read my change".into(),
                ..Default::default()
            }),
        ),
        proto::Outcome::Refused,
    );
    assert_eq!(msg_answer(&refused).refusal, "not_allowed");
    let refused = expect(&mut control, log_of("recipient+sender"), proto::Outcome::Refused);
    assert_eq!(msg_answer(&refused).refusal, "no_such_group");
    let groups = expect(
        &mut control,
        msg(&sender, Asked::Groups(msg_request::Groups {})),
        proto::Outcome::Done,
    );
    let Some(Answer::Groups(groups)) = &msg_answer(&groups).answer else { panic!("{groups:?}") };
    assert!(groups.groups.is_empty(), "{groups:?}");
}

#[test]
fn a_post_wakes_the_other_session_through_its_wake_socket_with_one_line() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let (a, b) = (WakeSocket::bind(&daemon, "a"), WakeSocket::bind(&daemon, "b"));
    join(&mut control, &a.caller(), "a", "g");
    join(&mut control, &b.caller(), "b", "g");

    let posted = expect(&mut control, post(&a.caller(), "the parser is in"), proto::Outcome::Done);

    assert_eq!(reached(&posted), [("b".to_string(), msg_answer::Reach::Woken)]);
    let lines = b.next_wake();
    assert_eq!(lines.len(), 1, "one line and no auth line: {lines:?}");
    assert_eq!(lines[0]["type"], "user");
    assert_eq!(
        lines[0]["message"]["content"],
        "[zeno] g: 1 new (#4), from a. Read it now, before you go on: zeno msg read --group g"
    );

    let again = expect(&mut control, post(&a.caller(), "and the lexer"), proto::Outcome::Done);
    assert_eq!(reached(&again), [("b".to_string(), msg_answer::Reach::AlreadyWoken)]);
}

/// A session whose wake socket was kept without its wake line, as an older `zeno msg` gave it, needs
/// its harness's adapter to be woken. A post made before the daemon has loaded that says the wake
/// waits, and it is made once the daemon has.
#[test]
fn a_wake_that_needs_an_adapter_waits_for_the_adapters_to_load() {
    let hold = std::env::temp_dir().join(format!("zeno-wake-hold-{}", std::process::id()));
    let mut daemon = daemon_with(&[("ZENO_DAEMON_DETECT_HOLD", hold.to_str().unwrap())]);
    let b = WakeSocket::bind(&daemon, "b");
    join(&mut daemon.connect(), &b.caller(), "b", "g");
    join(&mut daemon.connect(), &named("a"), "a", "g");
    std::fs::write(&hold, "").unwrap();
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);

    // By the API, whose posts say who made them, so a starting daemon takes them.
    let posted = daemon.api().ask(zeno_harness::post(api::NewPost {
        operation: "op-1".to_string(),
        group: "g".to_string(),
        to: vec!["b".to_string()],
        body: "the parser is in".to_string(),
        r#as: "a".to_string(),
        ..api::NewPost::default()
    }));
    std::fs::remove_file(&hold).unwrap();
    assert_eq!(posted.outcome(), api::Outcome::Done, "{:?}", posted.answer);
    let outcomes = &posted.posted().recipient_outcomes;
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0].disposition(), api::PostDisposition::Deferred, "{outcomes:?}");
    let lines = b.next_wake();
    let said = lines[0]["message"]["content"].as_str().unwrap_or_default();
    assert!(said.starts_with("[zeno] g: 1 new"), "{lines:?}");

    // Which the next daemon knows, too.
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);
    let again = expect(&mut daemon.connect(), post(&named("a"), "more"), proto::Outcome::Done);
    assert_eq!(reached(&again), [("b".to_string(), msg_answer::Reach::AlreadyWoken)]);
}

/// A harness outside Zeno's own declares its wake socket in its `adapter.toml`, and is woken with
/// the line it declares.
#[test]
fn a_harness_is_woken_with_the_line_its_adapter_declares() {
    let daemon =
        Daemon::start_detecting_laid_out("sprocket", Layout::Directory { adapter: true }, &[]);
    let mut control = daemon.connect();
    let (a, b) = (WakeSocket::bind(&daemon, "a"), WakeSocket::bind(&daemon, "b"));
    join(&mut control, &a.caller_running("sprocket"), "a", "g");
    join(&mut control, &b.caller_running("sprocket"), "b", "g");

    let posted = expect(&mut control, post(&a.caller(), "the parser is in"), proto::Outcome::Done);

    assert_eq!(reached(&posted), [("b".to_string(), msg_answer::Reach::Woken)]);
    let lines = b.next_wake();
    assert_eq!(
        lines,
        [serde_json::json!({
            "to_the_fake_agent": "[zeno] g: 1 new (#4), from a. Read it now, before you go on: zeno msg read --group g"
        })]
    );
}

/// A harness directory under `~/.zeno/harnesses/` whose adapter declares a wake socket in
/// `variable`, woken with `{"<id>": text}`: a file each, as [`Daemon::start_with_files`] takes
/// them.
fn declaring_a_wake_socket(id: &str, variable: &str) -> [(String, String); 2] {
    let adapter = format!(
        "contract = 1\nname = \"{id}\"\n\n[wake_socket]\ntransport = \"unix-line\"\n\
         environment = \"{variable}\"\nwake = '{{\"{id}\":{{text:json}}}}'\n"
    );
    [
        (format!("harnesses/{id}/manifest.toml"), zeno_harness::fake_agent_manifest(id)),
        (format!("harnesses/{id}/adapter.toml"), adapter),
    ]
}

impl WakeSocket {
    /// This socket, as a caller's environment offers it in `variable`: by its path alone,
    /// which the daemon looks at only when an adapter declares `variable`.
    fn offered_as(&self, variable: &str) -> msg_request::Inbox {
        msg_request::Inbox {
            socket: self.path.display().to_string(),
            variable: variable.to_string(),
            ..Default::default()
        }
    }
}

/// A caller whose environment names `offered`, as `zeno msg` sends it, with the harness its
/// hooks name, if any.
fn offering(offered: Vec<msg_request::Inbox>, harness: Option<&str>) -> msg_request::Caller {
    msg_request::Caller {
        offered,
        harness: harness.map(str::to_string),
        ..msg_request::Caller::default()
    }
}

/// A session started inside another's has both sessions' wake sockets in its environment. Its hooks
/// name its harness, and it is woken through its own wake socket rather than the outer session's.
#[test]
fn a_nested_session_is_woken_through_the_wake_socket_its_hooks_name() {
    let files = [
        declaring_a_wake_socket("gear", "GEAR_WAKE_SOCKET"),
        declaring_a_wake_socket("sprocket", "SPROCKET_WAKE_SOCKET"),
    ];
    let files: Vec<(&str, &str)> =
        files.iter().flatten().map(|(path, text)| (path.as_str(), text.as_str())).collect();
    let daemon = Daemon::start_with_files(&files);
    let mut control = daemon.connect();
    let (a, outer, inner) = (
        WakeSocket::bind(&daemon, "a"),
        WakeSocket::bind(&daemon, "outer"),
        WakeSocket::bind(&daemon, "inner"),
    );
    let nested = |harness| {
        offering(
            vec![outer.offered_as("GEAR_WAKE_SOCKET"), inner.offered_as("SPROCKET_WAKE_SOCKET")],
            harness,
        )
    };
    join(&mut control, &a.caller(), "a", "g");
    join(&mut control, &nested(Some("sprocket")), "b", "g");

    let posted = expect(&mut control, post(&a.caller(), "the parser is in"), proto::Outcome::Done);

    assert_eq!(reached(&posted), [("b".to_string(), msg_answer::Reach::Woken)]);
    assert!(inner.next_wake()[0]["sprocket"].is_string());
    assert!(outer.listener.accept().is_err(), "the outer session was woken for the inner one");

    // Without its hooks to say, two live wake sockets leave it with none rather than the outer one's,
    // and an agent with none is not the person.
    let unsure = expect(&mut control, read(&nested(None)), proto::Outcome::Refused);
    assert_eq!(msg_answer(&unsure).refusal, "not_the_human");
    let log = std::fs::read_to_string(daemon.root().join("daemon.log")).unwrap_or_default();
    assert!(log.contains("\"event\":\"msg.wake_socket.unchosen\""), "{log}");
}

/// A socket a session left behind in the environment of a session it started is no wake socket: of
/// the wake sockets offered, the one accepting a connection is the caller's, whichever comes first.
#[test]
fn a_caller_offered_a_stale_wake_socket_first_is_woken_through_the_live_one() {
    let files = [
        declaring_a_wake_socket("gear", "GEAR_WAKE_SOCKET"),
        declaring_a_wake_socket("sprocket", "SPROCKET_WAKE_SOCKET"),
    ];
    let files: Vec<(&str, &str)> =
        files.iter().flatten().map(|(path, text)| (path.as_str(), text.as_str())).collect();
    let daemon = Daemon::start_with_files(&files);
    let mut control = daemon.connect();
    let (a, stale, live) = (
        WakeSocket::bind(&daemon, "a"),
        WakeSocket::bind(&daemon, "stale"),
        WakeSocket::bind(&daemon, "live"),
    );
    let left_behind = stale.offered_as("GEAR_WAKE_SOCKET");
    drop(stale.listener);
    let b = offering(vec![left_behind, live.offered_as("SPROCKET_WAKE_SOCKET")], None);
    join(&mut control, &a.caller(), "a", "g");
    join(&mut control, &b, "b", "g");

    let posted = expect(&mut control, post(&a.caller(), "the parser is in"), proto::Outcome::Done);

    assert_eq!(reached(&posted), [("b".to_string(), msg_answer::Reach::Woken)]);
    assert!(live.next_wake()[0]["sprocket"].is_string());
}

/// Two harnesses can declare the same variable with different wakes, as a fork of a harness can.
/// A session whose hooks name its harness is woken with that harness's line.
#[test]
fn a_session_whose_hooks_name_its_harness_is_woken_as_that_harness_declares() {
    let files = [
        declaring_a_wake_socket("gear", "SESSION_WAKE_SOCKET"),
        declaring_a_wake_socket("sprocket", "SESSION_WAKE_SOCKET"),
    ];
    let files: Vec<(&str, &str)> =
        files.iter().flatten().map(|(path, text)| (path.as_str(), text.as_str())).collect();
    let daemon = Daemon::start_with_files(&files);
    let mut control = daemon.connect();
    let (a, b) = (WakeSocket::bind(&daemon, "a"), WakeSocket::bind(&daemon, "b"));
    join(&mut control, &a.caller(), "a", "g");
    join(
        &mut control,
        &offering(vec![b.offered_as("SESSION_WAKE_SOCKET")], Some("sprocket")),
        "b",
        "g",
    );

    let posted = expect(&mut control, post(&a.caller(), "the parser is in"), proto::Outcome::Done);

    assert_eq!(reached(&posted), [("b".to_string(), msg_answer::Reach::Woken)]);
    assert!(b.next_wake()[0]["sprocket"].is_string());
}

/// A session is woken the way its harness's adapter said when it joined, for as long as it
/// runs: an edit to the adapter, loaded while the session's socket stays live, changes the line
/// for sessions that join after it and not for one already speaking the old one.
#[test]
fn editing_an_adapter_leaves_a_running_session_woken_as_it_joined() {
    let daemon = Daemon::start_detecting_laid_out(
        "sprocket",
        Layout::Directory { adapter: true },
        &[("ZENO_DAEMON_OVERRIDES_LOOK_MS", "50")],
    );
    let mut control = daemon.connect();
    let (a, b, c) = (
        WakeSocket::bind(&daemon, "a"),
        WakeSocket::bind(&daemon, "b"),
        WakeSocket::bind(&daemon, "c"),
    );
    let joined = |wake_socket: &WakeSocket| {
        offering(vec![wake_socket.offered_as(zeno_harness::FAKE_WAKE_SOCKET)], None)
    };
    join(&mut control, &a.caller(), "a", "g");
    join(&mut control, &joined(&b), "b", "g");

    let adapter = daemon.root().join("home/.zeno/harnesses/sprocket/adapter.toml");
    let edited = std::fs::read_to_string(&adapter)
        .unwrap()
        .replace("to_the_fake_agent", "edited")
        .replace("Fake Agent", "Edited Agent");
    std::fs::write(&adapter, edited).unwrap();
    // The harnesses the daemon lists are the ones in use, so the new name says the edit is.
    until_some("the daemon to put the edited adapter in use", || {
        let asked = expect(
            &mut control,
            session(session_request::Request::ReadHarnesses(session_request::ReadHarnesses {})),
            proto::Outcome::Done,
        );
        let Some(proto::answer::Detail::Harnesses(harnesses)) = asked.answer.detail else {
            panic!("ReadHarnesses answered {:?}", asked.answer);
        };
        let sprocket = harnesses.manifests.into_iter().find(|manifest| manifest.id == "sprocket");
        sprocket.filter(|sprocket| sprocket.adapter == "Edited Agent").map(drop)
    });

    let posted = expect(&mut control, post(&a.caller(), "the parser is in"), proto::Outcome::Done);
    assert_eq!(reached(&posted), [("b".to_string(), msg_answer::Reach::Woken)]);
    assert!(b.next_wake()[0]["to_the_fake_agent"].is_string(), "b joined before the edit");

    join(&mut control, &joined(&c), "c", "g");
    expect(&mut control, post(&a.caller(), "and the lexer"), proto::Outcome::Done);
    assert!(c.next_wake()[0]["edited"].is_string(), "c joined after the edit");
}

/// A harness whose adapter declares no wake socket has none Zeno can write to: the wake fails, and
/// the participant is taken for gone rather than sent a line nobody declared.
#[test]
fn a_harness_with_no_declared_wake_socket_is_not_woken_through_one() {
    let daemon =
        Daemon::start_detecting_laid_out("sprocket", Layout::Directory { adapter: false }, &[]);
    let mut control = daemon.connect();
    let (a, b) = (WakeSocket::bind(&daemon, "a"), WakeSocket::bind(&daemon, "b"));
    join(&mut control, &a.caller(), "a", "g");
    join(&mut control, &b.caller_running("sprocket"), "b", "g");

    let posted = expect(&mut control, post(&a.caller(), "the parser is in"), proto::Outcome::Done);

    assert_ne!(reached(&posted), [("b".to_string(), msg_answer::Reach::Woken)]);
    assert!(b.listener.accept().is_err(), "the daemon wrote to a wake socket nobody declared");
    let log = std::fs::read_to_string(daemon.root().join("daemon.log")).unwrap_or_default();
    assert!(log.contains("\"event\":\"msg.wake.unencoded\""), "{log}");
}

#[test]
fn the_guard_refuses_a_post_on_unread_and_names_the_read_that_clears_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");
    expect(&mut control, post(&named("a"), "first"), proto::Outcome::Done);

    let refused = expect(&mut control, post(&named("b"), "too soon"), proto::Outcome::Refused);
    assert_eq!(msg_answer(&refused).refusal, "unread");
    assert!(refused.answer.reason.contains("zeno msg read --group g"), "{}", refused.answer.reason);

    let read = expect(&mut control, read(&named("b")), proto::Outcome::Done);
    assert_eq!(messages(&read), ["a: first"]);
    expect(&mut control, post(&named("b"), "now"), proto::Outcome::Done);
}

#[test]
fn a_log_and_every_cursor_survive_a_daemon_restart() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");
    expect(&mut control, post(&named("a"), "before the restart"), proto::Outcome::Done);

    // Killed rather than stopped: what a post was answered for is on disk the moment it is.
    drop(control);
    daemon.kill();
    daemon.restart();
    let mut control = daemon.connect();

    let log = expect(&mut control, log_of("g"), proto::Outcome::Done);
    assert_eq!(messages(&log), ["a: before the restart"]);
    // b's cursor came back too: the message is still unread, so the guard still holds.
    let refused = expect(&mut control, post(&named("b"), "too soon"), proto::Outcome::Refused);
    assert_eq!(msg_answer(&refused).refusal, "unread");
    let read = expect(&mut control, read(&named("b")), proto::Outcome::Done);
    assert_eq!(messages(&read), ["a: before the restart"]);
    let posted = expect(&mut control, post(&named("b"), "after"), proto::Outcome::Done);
    assert_eq!(reached(&posted), [("a".to_string(), msg_answer::Reach::Waiting)]);
}

#[test]
fn a_log_survives_a_handoff_to_a_new_daemon() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");
    expect(&mut control, post(&named("a"), "before the handoff"), proto::Outcome::Done);
    drop(control);

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let mut control = daemon.connect();
    let read = expect(&mut control, read(&named("b")), proto::Outcome::Done);
    assert_eq!(messages(&read), ["a: before the handoff"]);
}

#[test]
fn a_wait_returns_when_a_post_arrives_and_a_newer_wait_ends_the_older() {
    let daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");
    let wait = || msg(&named("b"), Asked::Wait(msg_request::Wait::default()));

    let mut logging = following(&daemon);
    let mut waiting = daemon.connect();
    waiting.send(wait());
    logging.logged_until("msg.waiting", zeno_harness::PATIENCE);
    let posted = expect(&mut control, post(&named("a"), "go"), proto::Outcome::Done);
    assert_eq!(reached(&posted), [("b".to_string(), msg_answer::Reach::Woken)]);
    let answered = until_answer(&mut waiting);
    let Some(Answer::Notices(notices)) = &answered.answer else { panic!("{answered:?}") };
    assert_eq!(notices.notices[0].group, "g");
    assert_eq!((notices.notices[0].first, notices.notices[0].last), (4, 4));

    expect(&mut control, read(&named("b")), proto::Outcome::Done);
    let mut older = daemon.connect();
    older.send(wait());
    // Each connection is served on a thread of its own, so the newer wait is sent only once the
    // older is in the daemon: sent together, the newer can arrive first and be the one ended.
    logging.logged_times_until("msg.waiting", 2, zeno_harness::PATIENCE);
    let mut newer = daemon.connect();
    newer.send(wait());
    let ended = until_answer(&mut older);
    assert_eq!(ended.refusal, "superseded");
}

/// A wait whose participant leaves can never be answered, so it ends rather than holding its
/// thread until the caller hangs up.
#[test]
fn leaving_ends_the_leavers_wait() {
    let daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");
    let mut logging = following(&daemon);
    let mut waiting = daemon.connect();
    waiting.send(msg(&named("b"), Asked::Wait(msg_request::Wait::default())));
    logging.logged_until("msg.waiting", zeno_harness::PATIENCE);

    let leave = Asked::Leave(msg_request::Leave { group: None });
    expect(&mut control, msg(&named("b"), leave), proto::Outcome::Done);
    assert_eq!(until_answer(&mut waiting).refusal, "left");
}

/// An agent that waits `--as` what its pane is called is the pane's participant, as it is
/// without `--as`: made a second participant, it lost the pane, and what was posted to it in the
/// group it was in no longer woke it.
#[test]
fn waiting_as_the_callsign_of_its_own_pane_keeps_the_agent_in_its_group() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let callsign = snapshot(&mut control)
        .panes
        .into_iter()
        .find(|record| record.pane == "p1")
        .and_then(|record| record.callsign)
        .expect("p1 was drawn a callsign");
    let in_pane = msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    let joining = Asked::Join(msg_request::Join { name: None, group: Some("g".into()) });
    expect(&mut control, msg(&in_pane, joining), proto::Outcome::Done);
    join(&mut control, &named("a"), "a", "g");

    let mut logging = following(&daemon);
    let mut waiting = daemon.connect();
    let as_callsign = msg_request::Caller { as_name: Some(callsign), ..in_pane };
    waiting.send(msg(&as_callsign, Asked::Wait(msg_request::Wait::default())));
    logging.logged_until("msg.waiting", zeno_harness::PATIENCE);

    let posted = expect(&mut control, post(&named("a"), "go"), proto::Outcome::Done);
    let reached: Vec<_> = reached(&posted).into_iter().map(|(name, _)| name).collect();
    assert_eq!(reached, ["p1"]);
    let answered = until_answer(&mut waiting);
    let Some(Answer::Notices(notices)) = &answered.answer else { panic!("{answered:?}") };
    assert_eq!(notices.notices[0].group, "g");

    let who = msg(&named("a"), Asked::Who(msg_request::Who { group: None }));
    let who = expect(&mut control, who, proto::Outcome::Done);
    let Some(Answer::Members(members)) = &msg_answer(&who).answer else { panic!() };
    let mut names: Vec<_> = members.members.iter().map(|member| member.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["a", "p1"]);
}

/// An agent cannot join under another open pane's id: a client reading a member called by a
/// pane's id takes it for that pane, and would show this agent's posts as that pane's. The pane's
/// own agent still may.
#[test]
fn an_agent_cannot_join_under_another_open_panes_id() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    daemon.run_agent("p2");
    let in_p2 = msg_request::Caller { pane: Some("p2".into()), ..Default::default() };
    let as_p1 = Asked::Join(msg_request::Join { name: Some("p1".into()), group: Some("g".into()) });

    let refused = expect(&mut control, msg(&in_p2, as_p1.clone()), proto::Outcome::Refused);
    assert_eq!(msg_answer(&refused).refusal, "name_of_pane", "{}", refused.answer.reason);
    assert!(
        refused.answer.reason.contains("p1 is the id of an open pane"),
        "{}",
        refused.answer.reason
    );

    daemon.run_agent("p1");
    let in_p1 = msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    expect(&mut control, msg(&in_p1, as_p1), proto::Outcome::Done);
}

/// A Claude Code session cannot finish exiting while the Stop hook's `msg wait` runs, and that
/// wait never hangs up on its own, so one whose pane closed would hold the dead session for the
/// hook's whole timeout. A wait from no pane is not that wait and stays.
#[test]
fn a_wait_ends_when_its_pane_closes_and_one_from_no_pane_does_not() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let in_pane = msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    let joining = Asked::Join(msg_request::Join { name: None, group: Some("g".into()) });
    expect(&mut control, msg(&in_pane, joining), proto::Outcome::Done);
    join(&mut control, &named("a"), "a", "g");

    let mut logging = following(&daemon);
    let mut from_pane = daemon.connect();
    from_pane.send(msg(&in_pane, Asked::Wait(msg_request::Wait::default())));
    let mut from_no_pane = daemon.connect();
    from_no_pane.send(msg(&named("a"), Asked::Wait(msg_request::Wait::default())));
    logging.logged_times_until("msg.waiting", 2, zeno_harness::PATIENCE);

    let closed = std::time::Instant::now();
    crate::reopen::close(&mut control, "p1");
    let ended = until_answer(&mut from_pane);
    assert_eq!(ended.refusal, "pane_closed", "{ended:?}");
    assert!(closed.elapsed() < std::time::Duration::from_secs(5), "{:?}", closed.elapsed());
    assert!(from_no_pane.next_message(std::time::Duration::from_secs(1)).is_none());
}

/// A pane's agent, running in `p1`, that has been through a turn, joined to `g` with a member `a`.
fn agent_after_a_turn(daemon: &Daemon, control: &mut Control) -> msg_request::Caller {
    make(
        control,
        proto::pane_request::Create {
            command: Some(format!("exec '{}'", daemon.agent_path().display())),
            ..create("p1", in_new_tab("t1"))
        },
    );
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    daemon.set_agent_state("p1", proto::AgentState::Working);
    daemon.set_agent_state("p1", proto::AgentState::Idle);
    let in_pane = msg_request::Caller { pane: Some("p1".into()), ..Default::default() };
    let joining = Asked::Join(msg_request::Join { name: None, group: Some("g".into()) });
    expect(control, msg(&in_pane, joining), proto::Outcome::Done);
    join(control, &named("a"), "a", "g");
    in_pane
}

/// A `wait` is one an agent or a script chose to run, perhaps in the background for a later turn,
/// so its agent starting a new turn does not end it.
#[test]
fn a_wait_outlasts_its_agents_next_turn() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    let in_pane = agent_after_a_turn(&daemon, &mut control);
    let mut logging = following(&daemon);
    let mut waiting = daemon.connect();
    waiting.send(msg(&in_pane, Asked::Wait(msg_request::Wait::default())));
    logging.logged_until("msg.waiting", zeno_harness::PATIENCE);

    daemon.set_agent_state("p1", proto::AgentState::Working);
    assert!(waiting.next_message(std::time::Duration::from_secs(2)).is_none());
}

/// The answer to the one request sent on `control`.
fn until_answer(control: &mut Control) -> proto::MsgAnswer {
    match control.next_message(zeno_harness::PATIENCE) {
        Some(proto::control_message::Message::Answer(proto::Answer {
            detail: Some(proto::answer::Detail::Msg(answer)),
            ..
        })) => answer,
        other => panic!("expected a msg answer, got {other:?}"),
    }
}

#[test]
fn a_session_whose_wake_socket_is_gone_is_not_woken_and_reads_as_gone() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let (a, b) = (WakeSocket::bind(&daemon, "a"), WakeSocket::bind(&daemon, "b"));
    join(&mut control, &a.caller(), "a", "g");
    join(&mut control, &b.caller(), "b", "g");
    let b_path = b.path.clone();
    drop(b);
    std::fs::remove_file(&b_path).unwrap();

    let posted = expect(&mut control, post(&a.caller(), "anyone?"), proto::Outcome::Done);
    assert_eq!(reached(&posted), [("b".to_string(), msg_answer::Reach::Gone)]);
    let who = msg(&named("reader"), Asked::Who(msg_request::Who { group: Some("g".into()) }));
    let who = expect(&mut control, who, proto::Outcome::Done);
    let Some(Answer::Members(members)) = &msg_answer(&who).answer else { panic!() };
    let liveness: Vec<_> =
        members.members.iter().map(|member| (member.name.as_str(), member.liveness())).collect();
    assert_eq!(liveness, [("a", msg_answer::Liveness::Alive), ("b", msg_answer::Liveness::Gone)]);
}

/// The pane's agent is the restarted session itself, which makes the one before it look alive
/// to anything judging by the pane; its own wake socket says whether it still runs.
#[test]
fn a_session_restarted_in_its_pane_takes_back_its_name() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    let in_p1 = |wake_socket: &WakeSocket| msg_request::Caller {
        pane: Some("p1".into()),
        ..wake_socket.caller()
    };
    let joining = |name: &str| {
        Asked::Join(msg_request::Join {
            name: Some(name.to_string()),
            group: Some("g".to_string()),
        })
    };
    let (first, second) = (WakeSocket::bind(&daemon, "first"), WakeSocket::bind(&daemon, "second"));
    expect(&mut control, msg(&in_p1(&first), joining("tests")), proto::Outcome::Done);

    let refused =
        expect(&mut control, msg(&in_p1(&second), joining("tests")), proto::Outcome::Refused);
    assert_eq!(msg_answer(&refused).refusal, "name_in_use", "{}", refused.answer.reason);

    let first_path = first.path.clone();
    drop(first);
    std::fs::remove_file(&first_path).unwrap();
    expect(&mut control, msg(&in_p1(&second), joining("tests")), proto::Outcome::Done);
    let who = msg(&named("reader"), Asked::Who(msg_request::Who { group: Some("g".into()) }));
    let who = expect(&mut control, who, proto::Outcome::Done);
    let Some(Answer::Members(members)) = &msg_answer(&who).answer else { panic!() };
    let tests: Vec<_> = members
        .members
        .iter()
        .map(|member| (member.name.as_str(), member.wake_socket.clone(), member.liveness()))
        .collect();
    let second_path = second.path.display().to_string();
    assert_eq!(tests, [("tests", Some(second_path), msg_answer::Liveness::Alive)]);
}

#[test]
fn a_closed_panes_id_is_refused_like_its_callsign() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let callsign = snapshot(&mut control).panes.remove(0).callsign.unwrap();
    let human = the_human();

    for target in ["p1", callsign.as_str()] {
        let posted = expect(&mut control, post_to(&human, target, target), DONE);
        assert_eq!(reached(&posted)[0].0, "p1");
    }
    crate::reopen::close(&mut control, "p1");

    let sender = named("sender");
    join(&mut control, &sender, "sender", "sender-room");
    let groups = |control: &mut Control| {
        let listed = expect(control, msg(&sender, Asked::Groups(msg_request::Groups {})), DONE);
        let Some(Answer::Groups(groups)) = &msg_answer(&listed).answer else {
            panic!("{listed:?}")
        };
        groups.groups.iter().map(|group| group.group.clone()).collect::<Vec<_>>()
    };
    let before = groups(&mut control);
    for target in [callsign.as_str(), "p1"] {
        let refusal =
            expect(&mut control, post_to(&sender, target, "too late"), proto::Outcome::Refused);
        assert_eq!(msg_answer(&refusal).refusal, "no_such_participant");
    }
    assert_eq!(groups(&mut control), before);
}

/// What a pane's program writes to its title bar reaches the refusal of a post that named the
/// pane by it, so the agent is told the id to use.
#[test]
fn a_post_to_a_panes_title_is_refused_naming_the_pane() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let titling = "printf '\\033]2;✳ BUILD LEAD\\033\\\\'; cat".to_string();
    make(
        &mut control,
        proto::pane_request::Create { command: Some(titling), ..create("p1", in_new_tab("t1")) },
    );
    join(&mut control, &named("a"), "a", "g");

    let refused = until_some("the pane's title to reach the refusal", || {
        let asked = expect(
            &mut control,
            post_to(&named("a"), "BUILD LEAD", "report"),
            proto::Outcome::Refused,
        );
        (msg_answer(&asked).refusal == "titled").then_some(asked)
    });
    assert!(
        refused.answer.reason.contains("post --to p1"),
        "the refusal should give the pane's id to post to: {}",
        refused.answer.reason
    );
}

/// A pane may be given the name a live agent joined by, since a given name need not be unique.
/// A post to that name then means both, so it is refused. The agent joined from no pane, so
/// nothing but the name reaches it: the refusal names the pane by its id and says the pane
/// shadows the agent. The pane's callsign still reaches it.
#[test]
fn a_pane_named_what_a_live_agent_joined_by_is_reached_by_its_callsign() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let envoy = WakeSocket::bind(&daemon, "envoy");
    join(&mut control, &envoy.caller(), "envoy", "g");
    join(&mut control, &named("a"), "a", "g");

    let made = proto::pane_request::Create {
        name: Some("envoy".to_string()),
        ..create("p2", beside("p1", proto::Side::Right))
    };
    expect(&mut control, pane(proto::pane_request::Request::Create(made)), proto::Outcome::Done);

    let refused =
        expect(&mut control, post_to(&named("a"), "envoy", "which?"), proto::Outcome::Refused);
    assert_eq!(msg_answer(&refused).refusal, "shadowed", "{}", refused.answer.reason);
    assert!(refused.answer.reason.contains("p2"), "{}", refused.answer.reason);
    let callsign = snapshot(&mut control)
        .panes
        .into_iter()
        .find(|record| record.pane == "p2")
        .and_then(|record| record.callsign)
        .expect("p2 was drawn a callsign");
    expect(&mut control, post_to(&named("a"), &callsign, "for you"), proto::Outcome::Done);
}

/// A post to the name a pane was made with, after the pane was renamed, is refused naming what
/// the pane is called now and its id: an agent addressing a peer by its `$ZENO_PANE_NAME`
/// learns what to say instead, rather than that nobody has the name.
#[test]
fn a_post_to_a_name_from_before_a_rename_says_what_the_pane_is_called_now() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let ledger = proto::pane_request::Create {
        name: Some("ledger".to_string()),
        ..create("p1", in_new_tab("t1"))
    };
    make(&mut control, ledger);
    let rename =
        proto::pane_request::Rename { pane: "p1".to_string(), name: Some("🤖 A".to_string()) };
    expect(&mut control, pane(proto::pane_request::Request::Rename(rename)), proto::Outcome::Done);
    join(&mut control, &named("a"), "a", "g");

    let refused =
        expect(&mut control, post_to(&named("a"), "ledger", "hi"), proto::Outcome::Refused);
    assert_eq!(msg_answer(&refused).refusal, "renamed", "{}", refused.answer.reason);
    let reason = &refused.answer.reason;
    assert!(reason.contains("🤖 A") && reason.contains("p1"), "{reason}");
}

#[test]
fn messages_are_kept_for_this_user_only_and_never_written_to_the_daemon_log() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let mut logging = following(&daemon);
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");
    let secret = "the body of a message, which only the store may hold";
    expect(&mut control, post(&named("a"), secret), proto::Outcome::Done);

    let store = daemon.socket_path().with_extension("msg");
    let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(store.clone()), 0o700);
    assert_eq!(mode(store.join("groups/g.log")), 0o600);
    assert_eq!(mode(store.join("state.json")), 0o600);
    assert!(std::fs::read_to_string(store.join("groups/g.log")).unwrap().contains(secret));

    let logged = logging.logged_until("msg.posted", zeno_harness::PATIENCE);
    assert!(logged.iter().any(|line| line.line.contains("msg.posted")), "{logged:?}");
    assert!(logged.iter().all(|line| !line.line.contains(secret)), "a body reached the log");
}

const DONE: proto::Outcome = proto::Outcome::Done;

/// A caller carrying no agent identity, which is the human (MIP-4, section 3; Fencil:
/// human-posts-from-agent-panes).
fn the_human() -> msg_request::Caller {
    msg_request::Caller::default()
}

fn post_to(caller: &msg_request::Caller, to: &str, body: &str) -> Service {
    addressed_post(caller, None, to, body)
}

fn addressed_post(
    caller: &msg_request::Caller,
    group: Option<&str>,
    to: &str,
    body: &str,
) -> Service {
    msg(
        caller,
        Asked::Post(msg_request::Post {
            group: group.map(str::to_string),
            to: vec![to.to_string()],
            body: body.to_string(),
            ..Default::default()
        }),
    )
}

#[cfg(target_os = "macos")]
#[test]
fn the_native_app_posts_as_the_person_with_an_agent_marker_or_ancestor() {
    use std::process::Command;

    use crate::claude_code::Scratch;

    if let Ok(socket) = std::env::var("NATIVE_MESSAGE_SOCKET") {
        drive_native_message(&socket);
        return;
    }
    let install = Scratch::new("native-message-app");
    let app = install.0.join("Zeno.app");
    let daemon = zeno_harness::daemon_in_bundle(env!("CARGO_BIN_EXE_zeno-daemon"), &app);
    let daemon = Daemon::start_detecting_with_plugins(daemon, &[]);
    let mut control = daemon.connect();
    let installed = app.join("Contents/MacOS/zeno");
    let ordinary = std::env::current_exe().unwrap();
    std::fs::copy(&ordinary, &installed).unwrap();

    join(&mut control, &named("lead"), "lead", "review");
    expect(
        &mut control,
        post_to(&named("lead"), "@human", "Can you review?"),
        proto::Outcome::Done,
    );

    let run = |binary: &std::path::Path, body: &str| {
        let output = Command::new(binary)
            .arg(NATIVE_MESSAGE_DRIVER)
            .arg("--exact")
            .env_clear()
            .env("NATIVE_MESSAGE_SOCKET", daemon.socket_path())
            .env("NATIVE_MESSAGE_BODY", body)
            .env("ANTIGRAVITY_CONVERSATION_ID", "inherited-marker")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    };
    run(&installed, "app with a marker");
    run(&ordinary, "ordinary process with a marker");

    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.type_into(
        "p1",
        &format!(
            "hook-run /usr/bin/env -i NATIVE_MESSAGE_SOCKET={} NATIVE_MESSAGE_BODY=app-under-agent {} {} --exact",
            daemon.socket_path().display(),
            installed.display(),
            NATIVE_MESSAGE_DRIVER,
        ),
    );
    let reported = daemon.root().join("home/fake-agent-reported");
    let status = until_some("the app under the agent to post", || {
        std::fs::read_to_string(&reported)
            .ok()?
            .lines()
            .find(|line| line.starts_with("hook-run "))
            .map(str::to_string)
    });
    assert_eq!(status, "hook-run 0");
}

#[cfg(target_os = "macos")]
const NATIVE_MESSAGE_DRIVER: &str =
    "messaging::the_native_app_posts_as_the_person_with_an_agent_marker_or_ancestor";

#[cfg(target_os = "macos")]
fn drive_native_message(socket: &str) {
    let body = std::env::var("NATIVE_MESSAGE_BODY").unwrap();
    let control =
        zeno_daemon_client::control::Control::open(std::path::Path::new(socket), "zeno", |_, _| {})
            .unwrap();
    let reply = control
        .as_human(Asked::Read(msg_request::Read::default()))
        .wait(zeno_harness::PATIENCE)
        .unwrap();
    if body == "ordinary process with a marker" {
        let Some(proto::answer::Detail::Msg(answer)) = reply.detail else { panic!("{reply:?}") };
        assert_eq!(answer.refusal, "not_the_human");
        return;
    }
    assert_eq!(reply.outcome(), proto::Outcome::Done, "{reply:?}");
    let pending = control.as_human(Asked::Post(msg_request::Post {
        to: vec!["lead".to_string()],
        body: body.clone(),
        ..Default::default()
    }));
    let reply = pending.wait(zeno_harness::PATIENCE).unwrap();
    assert_eq!(reply.outcome(), proto::Outcome::Done, "{reply:?}");
    let Some(proto::answer::Detail::Msg(answer)) = reply.detail else { panic!("{reply:?}") };
    assert_eq!(answer.caller, "@human");
    let mut observer = Control::connect(std::path::Path::new(socket));
    let reply = observer.ask(log_of("@human+lead"));
    let Some(Answer::Entries(entries)) = &msg_answer(&reply).answer else { panic!("{reply:?}") };
    let post = entries
        .groups
        .iter()
        .flat_map(|group| &group.entries)
        .find_map(|entry| match &entry.what {
            Some(msg_answer::entry::What::Post(post)) if post.body == body => Some(post),
            _ => None,
        })
        .expect("the reply is in the group");
    assert_eq!(post.author, "@human");
    assert_eq!(post.via_pane, None);
}

/// What the next event says waits for the human.
fn human_notice(window: &mut Control) -> msg_answer::Notice {
    loop {
        match window.next_event().event {
            Some(proto::event::Event::HumanNotice(notice)) => return notice,
            Some(
                proto::event::Event::MessagingChanged(_)
                | proto::event::Event::PluginActionsChanged(_),
            ) => {}
            other => panic!("expected what waits for the human, got {other:?}"),
        }
    }
}

/// Joining is news to a window, which lists the group with nothing waiting in it.
fn human_joined(window: &mut Control, group: &str) {
    let told = human_notice(window);
    assert_eq!((told.group.as_str(), told.count, told.member), (group, 0, true));
}

fn attend(window: &mut Control) -> proto::Snapshot {
    let asked = expect(window, attending_request(), proto::Outcome::Done);
    let Some(proto::answer::Detail::Snapshot(snapshot)) = asked.answer.detail else {
        panic!("a subscription answered without a snapshot");
    };
    snapshot
}

#[test]
fn a_join_that_moves_a_human_groups_member_invalidates_who_once() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.run_agent("p1");
    daemon.run_agent("p2");
    attend(&mut control);
    join(&mut control, &the_human(), "@human", "g");
    let caller = |pane: &str| msg_request::Caller {
        as_name: Some("partner".into()),
        pane: Some(pane.into()),
        ..Default::default()
    };
    join(&mut control, &caller("p1"), "partner", "g");
    daemon.type_into("p1", "quit");
    until(
        "the first agent to exit",
        || {
            snapshot(&mut control)
                .panes
                .iter()
                .any(|pane| pane.pane == "p1" && pane.harness.is_none())
        },
        || "the first agent is still running".to_string(),
    );
    let changed = |asked: &zeno_harness::Asked| {
        asked
            .events
            .iter()
            .filter(|event| matches!(event.event, Some(proto::event::Event::MessagingChanged(_))))
            .count()
    };
    let rejoin = Asked::Join(msg_request::Join { name: Some("partner".into()), group: None });
    let moved = expect(&mut control, msg(&caller("p2"), rejoin), DONE);
    assert_eq!(changed(&moved), 1);
    let unchanged = expect(&mut control, read(&caller("p2")), DONE);
    assert_eq!(changed(&unchanged), 0);
    join(&mut control, &named("a"), "a", "elsewhere");
    join(&mut control, &named("b"), "b", "elsewhere");
    let unrelated = expect(&mut control, post_to(&named("a"), "b", "hello"), DONE);
    assert_eq!(changed(&unrelated), 0);
}

#[test]
fn a_refused_member_change_removes_nobody_and_invalidates_nothing() {
    let daemon = daemon();
    let mut control = daemon.connect();
    attend(&mut control);
    join(&mut control, &the_human(), "@human", "g");
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");
    let change = Asked::GroupMembers(msg_request::GroupMembers {
        group: "g".into(),
        add: vec![],
        remove: vec!["b".into(), "missing".into()],
    });
    let refused = expect(&mut control, msg(&the_human(), change), proto::Outcome::Refused);
    assert_eq!(
        refused
            .events
            .iter()
            .filter(|event| matches!(event.event, Some(proto::event::Event::MessagingChanged(_))))
            .count(),
        0
    );
    let asked = expect(
        &mut control,
        msg(&the_human(), Asked::Who(msg_request::Who { group: Some("g".into()) })),
        DONE,
    );
    let Some(Answer::Members(members)) = &msg_answer(&asked).answer else { panic!("no members") };
    assert!(members.members.iter().any(|member| member.name == "b"));
}

#[test]
fn membership_changes_in_a_read_group_each_invalidate_once() {
    let daemon = daemon();
    let mut control = daemon.connect();
    attend(&mut control);
    join(&mut control, &the_human(), "@human", "g");
    join(&mut control, &named("a"), "a", "g");
    expect(&mut control, read(&the_human()), DONE);
    let joining =
        Asked::Join(msg_request::Join { name: Some("third".into()), group: Some("g".into()) });
    let joined = expect(&mut control, msg(&named("third"), joining), DONE);
    let left = expect(
        &mut control,
        msg(&named("third"), Asked::Leave(msg_request::Leave { group: Some("g".into()) })),
        DONE,
    );
    for asked in [&joined, &left] {
        assert_eq!(
            asked
                .events
                .iter()
                .filter(|event| matches!(
                    event.event,
                    Some(proto::event::Event::MessagingChanged(_))
                ))
                .count(),
            1
        );
    }
}

#[test]
fn a_wait_as_a_named_member_does_not_move_it() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.run_agent("p1");
    daemon.run_agent("p2");
    join(&mut control, &the_human(), "@human", "g");
    let caller = |pane: &str| msg_request::Caller {
        as_name: Some("partner".into()),
        pane: Some(pane.into()),
        ..Default::default()
    };
    join(&mut control, &caller("p1"), "partner", "g");
    daemon.type_into("p1", "quit");
    until(
        "the first agent to exit",
        || {
            snapshot(&mut control)
                .panes
                .iter()
                .any(|pane| pane.pane == "p1" && pane.harness.is_none())
        },
        || "the first agent is still running".to_string(),
    );
    attend(&mut control);
    let wait = Asked::Wait(msg_request::Wait { group: Some("g".into()), timeout_ms: Some(1) });
    let asked = expect(&mut control, msg(&caller("p2"), wait), proto::Outcome::Refused);
    assert_eq!(msg_answer(&asked).refusal, "timed_out");
    assert!(
        !asked
            .events
            .iter()
            .any(|event| matches!(event.event, Some(proto::event::Event::MessagingChanged(_))))
    );
}

/// A window attending the daemon hears of each message that wakes the human, once, and of
/// nothing said between agents; the human reading clears it (MIP-4, section 10; Fencil:
/// messaging-human-participant-and-home).
#[test]
fn a_window_hears_each_message_for_the_human_once_and_no_chatter() {
    let daemon = daemon();
    let mut window = daemon.connect();
    assert_eq!(attend(&mut window).human, []);
    let mut control = daemon.connect();
    join(&mut control, &the_human(), "@human", "g");
    human_joined(&mut window, "g");
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");

    let post = |to, body| addressed_post(&named("a"), Some("g"), to, body);
    let posted = expect(&mut control, post("@human", "need input"), DONE);
    assert_eq!(reached(&posted), [("@human".to_string(), msg_answer::Reach::Woken)]);
    let told = human_notice(&mut window);
    assert_eq!(told.said, "", "an agent's words stay in the transcript");
    assert_eq!((told.group.as_str(), told.first, told.last, told.count), ("g", 5, 5, 1));
    assert_eq!(told.from, ["a"]);

    expect(&mut control, post("b", "the lexer is yours"), DONE);
    expect(&mut control, post("@human", "and this"), DONE);
    // The next word is about the third message: the second, to b, said nothing to the window.
    let told = human_notice(&mut window);
    assert_eq!((told.first, told.last, told.count, told.to_you), (5, 7, 2, 2));

    expect(&mut control, read(&the_human()), DONE);
    let told = human_notice(&mut window);
    assert_eq!((told.group.as_str(), told.count), ("g", 0));
}

#[test]
fn acting_as_the_human_keeps_the_agents_wake_socket_and_human_unread_separate() {
    let daemon = daemon();
    let mut window = daemon.connect();
    attend(&mut window);
    let mut control = daemon.connect();
    let wake_socket = WakeSocket::bind(&daemon, "worker");
    join(&mut control, &wake_socket.caller(), "worker", "agents");
    let as_human = msg_request::Caller { as_name: Some("@human".into()), ..wake_socket.caller() };
    expect(
        &mut control,
        msg(
            &as_human,
            Asked::GroupNew(msg_request::GroupNew {
                group: "human-group".into(),
                policy: None,
                paused: false,
                ..Default::default()
            }),
        ),
        DONE,
    );
    human_joined(&mut window, "human-group");
    join(&mut control, &named("sender"), "sender", "human-group");

    expect(&mut control, post_to(&named("sender"), "@human", "human only"), DONE);
    let notice = human_notice(&mut window);
    assert_eq!((notice.group.as_str(), notice.count), ("human-group", 1));

    let agent_read = expect(&mut control, read(&wake_socket.caller()), DONE);
    assert!(messages(&agent_read).is_empty());
    let human_read = expect(&mut control, read(&the_human()), DONE);
    assert_eq!(messages(&human_read), ["sender: human only"]);
    assert_eq!(human_notice(&mut window).count, 0);

    expect(&mut control, post(&wake_socket.caller(), "agent again"), DONE);
    let logged = expect(&mut control, log_of("agents"), DONE);
    assert_eq!(messages(&logged), ["worker: agent again"]);
}

/// Removed from a group by a member, the human has left it, so nothing waits there any more.
#[test]
fn a_window_hears_nothing_waits_once_the_human_is_removed_from_the_group() {
    let daemon = daemon();
    let mut window = daemon.connect();
    attend(&mut window);
    let mut control = daemon.connect();
    join(&mut control, &the_human(), "@human", "g");
    human_joined(&mut window, "g");
    join(&mut control, &named("a"), "a", "g");
    expect(&mut control, post_to(&named("a"), "@human", "need input"), DONE);
    assert_eq!(human_notice(&mut window).count, 1);

    let remove = Asked::GroupMembers(msg_request::GroupMembers {
        group: "g".to_string(),
        add: Vec::new(),
        remove: vec!["@human".to_string()],
    });
    expect(&mut control, msg(&named("a"), remove), DONE);
    let told = human_notice(&mut window);
    assert_eq!((told.group.as_str(), told.count, told.member), ("g", 0, false));
}

/// A group whose policy changes may wake the human for what is already there, or no longer:
/// the window is told what waits under the new one, rather than keeping the old count until
/// the next message.
#[test]
fn a_window_hears_what_waits_for_the_human_under_a_new_policy() {
    let daemon = daemon();
    let mut window = daemon.connect();
    attend(&mut window);
    let mut control = daemon.connect();
    join(&mut control, &the_human(), "@human", "g");
    human_joined(&mut window, "g");
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");
    for body in ["one", "two", "three"] {
        expect(&mut control, post(&named("a"), body), DONE);
        human_notice(&mut window);
    }
    let ringing = |names: &[&str]| {
        let names = names.iter().map(ToString::to_string).collect();
        let ring = HashMap::from([("*".to_string(), msg_request::Names { names })]);
        let policy = msg_request::Policy { ring, ..default_policy() };
        Asked::GroupSet(msg_request::GroupSet {
            group: "g".to_string(),
            policy: Some(policy),
            ..Default::default()
        })
    };

    expect(&mut control, msg(&named("a"), ringing(&["*"])), DONE);
    let told = human_notice(&mut window);
    assert_eq!((told.group.as_str(), told.count), ("g", 0), "the agents' ring kept the banner");

    expect(&mut control, msg(&named("a"), ringing(&["*", "@human"])), DONE);
    let told = human_notice(&mut window);
    assert_eq!((told.group.as_str(), told.count), ("g", 3), "ringing the human again said nothing");
}

#[test]
fn omitting_may_override_allows_any_author_again() {
    let daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &named("director"), "director", "g");
    let set = |may_override: Option<&[&str]>| {
        let may_override = may_override.map(|names| msg_request::Names {
            names: names.iter().map(ToString::to_string).collect(),
        });
        let policy = msg_request::Policy { may_override, ..default_policy() };
        msg(
            &named("director"),
            Asked::GroupSet(msg_request::GroupSet {
                group: "g".to_string(),
                policy: Some(policy),
                ..Default::default()
            }),
        )
    };
    let may_override = |control: &mut Control| {
        let asked = expect(
            control,
            msg(&named("director"), Asked::Groups(msg_request::Groups::default())),
            DONE,
        );
        let Some(Answer::Groups(groups)) = msg_answer(&asked).answer.clone() else {
            panic!("expected the groups");
        };
        groups.groups[0]
            .policy
            .clone()
            .and_then(|policy| policy.may_override)
            .map(|names| names.names)
    };

    expect(&mut control, set(Some(&["director"])), DONE);
    assert_eq!(may_override(&mut control), Some(vec!["director".to_string()]));
    expect(&mut control, set(None), DONE);
    assert_eq!(may_override(&mut control), None);

    expect(&mut control, set(Some(&["*"])), DONE);
    assert_eq!(may_override(&mut control), Some(vec!["*".to_string()]));
}

/// The default policy, as the schema writes it.
fn default_policy() -> msg_request::Policy {
    let names = |names: &[&str]| msg_request::Names {
        names: names.iter().map(ToString::to_string).collect(),
    };
    msg_request::Policy {
        ring: HashMap::from([("*".to_string(), names(&["*", "@human"]))]),
        allow: HashMap::from([("*".to_string(), names(&["*"]))]),
        membership: vec!["*".to_string()],
        may_override: None,
        delivery: None,
    }
}

/// With no window attending, the human is not woken, and what waits is in the snapshot of the
/// window that attends next, a daemon that took over from this one included: messages to the
/// human wait unread and notify at the next launch (MIP-4, section 10; Fencil:
/// messaging-human-participant-and-home).
#[test]
fn what_waits_for_the_human_reaches_the_next_window_to_attend() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &the_human(), "@human", "g");
    join(&mut control, &named("a"), "a", "g");
    // A subscriber that is not a window, `zeno window --watch` say, is no one to tell.
    let mut watching = daemon.connect();
    expect(&mut watching, subscribe_request(), DONE);

    let posted = expect(&mut control, post_to(&named("a"), "@human", "need input"), DONE);
    assert_eq!(reached(&posted), [("@human".to_string(), msg_answer::Reach::Waiting)]);
    drop((control, watching));

    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), DONE, "{}", answer.reason);
    let mut window = daemon.connect();
    let waiting = attend(&mut window).human;
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!((waiting[0].group.as_str(), waiting[0].count, waiting[0].to_you), ("g", 1, 1));
}

/// A follow of a log is answered once an entry lands after where it follows from, which is
/// what `zeno msg log --follow` asks again and again.
#[test]
fn a_follow_of_a_log_is_answered_by_the_next_entry() {
    let daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &named("a"), "a", "g");
    let head = 2;
    let follow = Asked::Log(msg_request::Log {
        group: "g".to_string(),
        since: head,
        follow: true,
        ..Default::default()
    });

    let mut logging = following(&daemon);
    let mut following = daemon.connect();
    following.send(msg(&named("reader"), follow));
    logging.logged_until("msg.following", zeno_harness::PATIENCE);
    join(&mut control, &named("b"), "b", "g");
    expect(&mut control, post(&named("a"), "go"), DONE);

    let answered = until_answer(&mut following);
    let Some(Answer::Entries(entries)) = &answered.answer else { panic!("{answered:?}") };
    let seqs: Vec<u64> = entries.groups[0].entries.iter().map(|entry| entry.number).collect();
    // Woken by b's join, and answered with whatever had landed by the time it looked.
    assert_eq!(seqs.first(), Some(&3), "{entries:?}");
}

/// Deleting a group takes its log off the disk, keeping only the last number it issued, ends a
/// wait and a follow kept to it, tells the window nothing waits for the human there, and answers
/// with what went.
#[test]
fn deleting_a_group_removes_its_log_and_ends_what_was_kept_to_it() {
    let daemon = daemon();
    let mut window = daemon.connect();
    attend(&mut window);
    let mut control = daemon.connect();
    join(&mut control, &the_human(), "@human", "g");
    human_joined(&mut window, "g");
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");
    expect(&mut control, addressed_post(&named("a"), Some("g"), "@human", "need input"), DONE);
    assert_eq!(human_notice(&mut window).count, 1);
    let log = daemon.socket_path().with_extension("msg").join("groups/g.log");
    assert!(log.exists());

    let mut logging = following(&daemon);
    let mut waiting = daemon.connect();
    let wait = msg_request::Wait { group: Some("g".to_string()), ..msg_request::Wait::default() };
    waiting.send(msg(&named("b"), Asked::Wait(wait)));
    logging.logged_until("msg.waiting", zeno_harness::PATIENCE);
    let mut following = daemon.connect();
    let follow = Asked::Log(msg_request::Log {
        group: "g".to_string(),
        since: 99,
        follow: true,
        ..Default::default()
    });
    following.send(msg(&named("reader"), follow));
    logging.logged_until("msg.following", zeno_harness::PATIENCE);

    let delete = Asked::GroupDelete(msg_request::GroupDelete { group: "g".to_string() });
    let deleted = expect(&mut control, msg(&named("a"), delete), DONE);
    let Some(Answer::Deleted(deleted)) = &msg_answer(&deleted).answer else {
        panic!("{deleted:?}")
    };
    assert_eq!((deleted.group.as_str(), deleted.entries), ("g", 5));
    assert_eq!(deleted.let_go, ["@human", "a", "b"]);

    let kept = std::fs::read_to_string(&log).unwrap();
    assert_eq!(kept, "{\"deleted_after\":5}\n", "the log is still at {}", log.display());
    assert_eq!(until_answer(&mut waiting).refusal, "left");
    assert_eq!(until_answer(&mut following).refusal, "no_such_group");
    let told = human_notice(&mut window);
    assert_eq!((told.group.as_str(), told.count), ("g", 0));
    let logged = logging.logged_until("msg.group.deleted", zeno_harness::PATIENCE);
    assert!(logged.iter().all(|line| !line.line.contains("need input")), "a body reached the log");
}

/// What the app calls the human reaches every answer that may show it, and an app that names
/// nobody leaves the address to show alone (MIP-4, section 10).
#[test]
fn an_answer_says_what_the_app_calls_the_human() {
    let daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &the_human(), "@human", "g");
    let who = || msg(&named("a"), Asked::Who(msg_request::Who { group: None }));
    assert_eq!(msg_answer(&expect(&mut control, who(), DONE)).human_name, "");

    let name = |name: Option<&str>| {
        let set = proto::SetHumanName { name: name.map(str::to_string) };
        session(session_request::Request::SetHumanName(set))
    };
    expect(&mut control, name(Some("Alex")), DONE);
    assert_eq!(msg_answer(&expect(&mut control, who(), DONE)).human_name, "Alex");
    assert_eq!(snapshot(&mut control).settings.unwrap().human_name.as_deref(), Some("Alex"));

    expect(&mut control, name(Some("")), DONE);
    assert_eq!(msg_answer(&expect(&mut control, who(), DONE)).human_name, "");
}

/// A log asked for its newest entries answers with the latest page and says one comes before
/// it; the page before the oldest entry held follows on from there. A follow takes no `before`,
/// since nothing can land below a number the log has passed.
#[test]
fn a_log_is_paged_newest_first() {
    let daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &named("a"), "a", "g");
    for body in ["one", "two", "three"] {
        expect(&mut control, post(&named("a"), body), DONE);
    }
    let page = |newest, before| {
        let log = msg_request::Log {
            group: "g".to_string(),
            newest: Some(newest),
            before,
            ..Default::default()
        };
        msg(&named("reader"), Asked::Log(log))
    };
    let earlier = |asked: &zeno_harness::Asked| match &msg_answer(asked).answer {
        Some(Answer::Entries(entries)) => entries.groups[0].earlier,
        other => panic!("a log answered with {other:?}"),
    };

    let latest = expect(&mut control, page(2, None), DONE);
    assert_eq!(messages(&latest), ["a: two", "a: three"]);
    assert!(earlier(&latest));
    let before = expect(&mut control, page(2, Some(4)), DONE);
    assert_eq!(messages(&before), ["a: one"]);
    assert!(earlier(&before), "#2, a's join, is still before #3");
    let first = expect(&mut control, page(2, Some(2)), DONE);
    assert!(!earlier(&first));

    let follow = msg_request::Log {
        group: "g".to_string(),
        follow: true,
        before: Some(4),
        ..Default::default()
    };
    let refused =
        expect(&mut control, msg(&named("reader"), Asked::Log(follow)), proto::Outcome::Refused);
    assert_eq!(msg_answer(&refused).refusal, "bad_page");
}

/// A question keeps the answers it offers, a reply keeps the one it picks, and the log answers
/// with both; a reply picking an answer its question did not offer is refused in words naming
/// those it did.
#[test]
fn a_question_keeps_its_answers_and_a_reply_its_pick() {
    let daemon = daemon();
    let mut control = daemon.connect();
    join(&mut control, &named("a"), "a", "g");
    join(&mut control, &named("b"), "b", "g");
    let question = msg_request::Post {
        to: vec!["b".to_string()],
        body: "ship it?".to_string(),
        options: vec!["Yes".to_string(), "Not yet".to_string()],
        ..Default::default()
    };
    let asked = expect(&mut control, msg(&named("a"), Asked::Post(question)), DONE);
    let Some(Answer::Posted(asked)) = &msg_answer(&asked).answer else { panic!("{asked:?}") };
    expect(&mut control, read(&named("b")), DONE);
    let reply = |answer: &str| {
        let post = msg_request::Post {
            to: vec!["a".to_string()],
            body: format!("Answer: {answer}"),
            answering: Some(msg_request::Answering {
                question: asked.seq,
                answer: answer.to_string(),
            }),
            ..Default::default()
        };
        msg(&named("b"), Asked::Post(post))
    };

    let refused = expect(&mut control, reply("Maybe"), proto::Outcome::Refused);
    assert_eq!(msg_answer(&refused).refusal, "not_offered");
    assert!(refused.answer.reason.contains("\"Yes\", \"Not yet\""), "{}", refused.answer.reason);
    expect(&mut control, reply("Yes"), DONE);

    let logged = expect(&mut control, log_of("g"), DONE);
    let Some(Answer::Entries(entries)) = &msg_answer(&logged).answer else { panic!() };
    let said: Vec<_> = entries.groups[0]
        .entries
        .iter()
        .filter_map(|entry| match &entry.what {
            Some(msg_answer::entry::What::Post(message)) => {
                Some((message.options.clone(), message.answering.clone()))
            }
            _ => None,
        })
        .collect();
    let picked = msg_request::Answering { question: asked.seq, answer: "Yes".to_string() };
    assert_eq!(
        said,
        [(vec!["Yes".to_string(), "Not yet".to_string()], None), (Vec::new(), Some(picked))]
    );
}
