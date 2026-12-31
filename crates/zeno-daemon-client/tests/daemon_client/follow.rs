//! Following a daemon as the core's backend, against the real daemon.

use std::collections::BTreeMap;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use zeno_core::callsigns::CallsignSettings;
use zeno_core::config::{ClipboardWrite, Cursor, CursorStyle, OpenUrls, Shell, ShellMode};
use zeno_core::daemon_settings::DaemonSettings;
use zeno_core::input::NotSent;
use zeno_core::intent::{
    BackendChannel, BackendIntent, NewPane, NewPaneBody, PanePlacement, Parent, Side,
};
use zeno_core::mirror::Mirror;

use zeno_core::mirror::backend::{PaneId, TabId};

static NEXT_TAB: AtomicU32 = AtomicU32::new(10);
use zeno_core::names::{Mint, Minter};
use zeno_core::pane_text::Scope;
use zeno_core::telemetry::TelemetrySettings;
use zeno_daemon_client::backend::DaemonBackend;
use zeno_daemon_client::follow::{Connection, Follower, Following, Notice};
use zeno_daemon_client::records;
use zeno_daemon_proto::{self as proto, connection};
use zeno_harness::requests::{snapshot, until_text};
use zeno_harness::{Daemon, PATIENCE, Pump, Relay, until, until_some};

struct Followed {
    follower: Follower,
    mirror: Arc<Mutex<Mirror>>,
    notices: Arc<Mutex<Vec<Notice>>>,
    backend: DaemonBackend,
}

fn follow(daemon: &Daemon) -> Followed {
    follow_as(daemon, false)
}

/// Follows `daemon` as a window does one on this machine, or, when `remote`, one it reaches over
/// ssh.
fn follow_as(daemon: &Daemon, remote: bool) -> Followed {
    follow_at(daemon.socket_path(), remote)
}

fn follow_at(socket: &Path, remote: bool) -> Followed {
    follow_with(Following { remote, ..crate::following(socket) })
}

fn follow_with(following: Following) -> Followed {
    let mirror = Arc::new(Mutex::new(Mirror::new()));
    let notices = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&notices);
    let follower = Follower::start(
        following,
        Arc::clone(&mirror),
        Arc::new(move |notice| heard.lock().unwrap().push(notice)),
    )
    .unwrap();
    let backend = DaemonBackend::new(
        follower.connection(),
        Arc::clone(&mirror),
        Arc::new(Mutex::new(Minter::new(Mint::Drawn))),
        BTreeMap::from([("ZENO_SOCKET".to_string(), "/tmp/window.sock".to_string())]),
        "the test daemon".to_string(),
    );
    let state = Followed { follower, mirror, notices, backend };
    state.bootstrapped(1);
    state
}

impl Followed {
    /// Waits until the mirror has been bootstrapped this many times.
    fn bootstrapped(&self, times: usize) {
        until_some(&format!("{times} bootstrap(s)"), || {
            let heard = self.notices.lock().unwrap();
            let count = heard.iter().filter(|n| matches!(n, Notice::Bootstrapped { .. })).count();
            (count >= times).then_some(())
        });
    }
}

/// Everything a request did arrives before its answer, so a submit returns with its effect in
/// the mirror and nothing has to wait for it.
#[test]
fn a_request_has_taken_effect_in_the_mirror_by_the_time_it_returns() {
    let daemon = Daemon::start_built();
    let followed = follow(&daemon);

    let made = followed
        .backend
        .submit(&BackendIntent::CreatePane {
            placement: PanePlacement::NewTab { tab: TabId::new("t1"), hidden: false },
            new: NewPane { name: Some("first".into()), ..NewPane::default() },
        })
        .unwrap();
    let (pane, tab) = (made.created.unwrap(), TabId::new("t1"));
    {
        let mirror = followed.mirror.lock().unwrap();
        let held = mirror.pane(&pane).expect("the new pane is in the mirror already");
        assert_eq!(held.tab, tab);
        assert_eq!(held.name.as_deref(), Some("first"));
    }

    let split = followed
        .backend
        .submit(&BackendIntent::CreatePane {
            placement: PanePlacement::Beside {
                pane: pane.clone(),
                side: Side::Left,
                ratio: None,
                join_zoom: false,
            },
            new: NewPane::default(),
        })
        .unwrap()
        .created
        .unwrap();
    let mirror = followed.mirror.lock().unwrap();
    let tree = mirror.tree(&tab).unwrap().to_string();
    assert_eq!(tree, format!("columns({split}, {pane}@0.5)"), "the new pane is on the left");
}

/// A hidden helper goes into the hidden tab its parent's helpers share, named for the parent when
/// the first of them makes it, and the mirror says whose helper each one is.
#[test]
fn a_parents_hidden_helpers_land_in_one_tab_named_for_it() {
    let daemon = Daemon::start_built();
    let followed = follow(&daemon);
    let tab = |name: &str, parent: Option<Parent>| BackendIntent::CreatePane {
        placement: PanePlacement::NewTab { tab: TabId::new(name), hidden: parent.is_some() },
        new: NewPane {
            body: NewPaneBody::Terminal { cwd: None, run: None, parent, prompt: None, typed: None },
            ..NewPane::default()
        },
    };
    let parent = followed.backend.submit(&tab("t1", None)).unwrap().created.unwrap();
    let helper = |name: &str| {
        tab(name, Some(Parent { pane: parent.clone(), name: "🤖 integrator".to_string() }))
    };
    let first = followed.backend.submit(&helper("t2")).unwrap().created.unwrap();
    let second = followed.backend.submit(&helper("t3")).unwrap().created.unwrap();

    let mirror = followed.mirror.lock().unwrap();
    let (first, second) = (mirror.pane(&first).unwrap(), mirror.pane(&second).unwrap());
    assert_eq!(first.tab, second.tab, "one tab for both");
    assert_eq!((&first.parent, &second.parent), (&Some(parent.clone()), &Some(parent)));
    let shared = mirror.tab(&first.tab).unwrap();
    assert!(shared.hidden);
    assert_eq!(shared.label.as_deref(), Some("🤖 integrator's helpers"));
    assert!(mirror.tab(&TabId::new("t3")).is_none(), "no tab under the name nobody needed");
}

/// A zoom is a toggle to the window and a state to the daemon, read from the mirror.
#[test]
fn zooming_twice_puts_the_tab_back() {
    let daemon = Daemon::start_built();
    let followed = follow(&daemon);
    let made = followed.backend.submit(&BackendIntent::CreatePane {
        placement: PanePlacement::NewTab {
            tab: TabId::new(format!("t{}", NEXT_TAB.fetch_add(1, Ordering::Relaxed))),
            hidden: false,
        },
        new: NewPane::default(),
    });
    let pane = made.unwrap().created.unwrap();
    let zoomed = |followed: &Followed, pane: &PaneId| {
        let mirror = followed.mirror.lock().unwrap();
        mirror.tab(&mirror.pane(pane).unwrap().tab).unwrap().zoomed.clone()
    };
    followed.backend.submit(&BackendIntent::ZoomPane { pane: pane.clone() }).unwrap();
    assert!(zoomed(&followed, &pane).is_empty());
    followed
        .backend
        .submit(&BackendIntent::CreatePane {
            placement: PanePlacement::Beside {
                pane: pane.clone(),
                side: Side::Left,
                ratio: None,
                join_zoom: false,
            },
            new: NewPane::default(),
        })
        .unwrap();
    followed.backend.submit(&BackendIntent::ZoomPane { pane: pane.clone() }).unwrap();
    assert_eq!(zoomed(&followed, &pane), std::slice::from_ref(&pane));
    followed.backend.submit(&BackendIntent::ZoomPane { pane: pane.clone() }).unwrap();
    assert!(zoomed(&followed, &pane).is_empty());
}

/// A pane holding more history than one answer carries reads back ending at its newest row,
/// and says the older rows were left out. The newest rows are what a read is for: `--rows N`
/// takes its tail, and an agent reads a neighbour to see what it just did.
#[test]
fn a_read_longer_than_one_answer_ends_at_the_newest_row() {
    let daemon = Daemon::start_built();
    let followed = follow(&daemon);
    let settings = DaemonSettings { scrollback_bytes: Some(1 << 30), ..DaemonSettings::default() };
    followed.follower.configure(&settings);
    let mut control = daemon.connect();
    until_some("the scrollback setting to arrive", || {
        let settings = snapshot(&mut control).settings.unwrap_or_default();
        (settings.scrollback_bytes == Some(1 << 30)).then_some(())
    });

    // About 5.7 MB of text, past the daemon's 4 MiB page, in rows too short to wrap.
    let run = "awk 'BEGIN { for (i = 0; i < 80000; i++) printf \"%070d\\n\", i; \
               print \"THE-END\" }'";
    let made = followed.backend.submit(&BackendIntent::CreatePane {
        placement: PanePlacement::NewTab {
            tab: TabId::new(format!("t{}", NEXT_TAB.fetch_add(1, Ordering::Relaxed))),
            hidden: false,
        },
        new: NewPane {
            body: NewPaneBody::Terminal {
                cwd: None,
                run: Some(run.into()),
                parent: None,
                prompt: None,
                typed: None,
            },
            ..NewPane::default()
        },
    });
    let pane = made.unwrap().created.unwrap();

    let read = until_some("the pane's last row to be read back", || {
        let read = followed.backend.read(&pane, Scope::Newest(0)).unwrap();
        read.text.contains("THE-END").then_some(read)
    });
    assert!(read.truncated, "a read that left out the oldest rows has to say so");
    assert!(
        !read.text.contains(&format!("{:070}\n", 0)),
        "the read began at the oldest row, so it holds more than one answer can"
    );

    // Asked for its last rows, the daemon sends those and nothing older: the end of the
    // output, and the shell's prompt after it.
    let newest = followed.backend.read(&pane, Scope::Newest(3)).unwrap();
    assert_eq!(newest.text.lines().count(), 3, "{:?}", newest.text);
    assert!(newest.text.contains("THE-END"), "{:?}", newest.text);
    assert!(newest.text.len() < 1024, "{} bytes for three rows", newest.text.len());
    assert!(newest.truncated, "the rows above were left out");
}

/// A daemon that died and came back is followed again from a fresh snapshot, and the window
/// was told it went stale in between.
#[test]
fn a_daemon_that_comes_back_is_followed_again() {
    let mut daemon = Daemon::start_built();
    let followed = follow(&daemon);
    followed
        .backend
        .submit(&BackendIntent::CreatePane {
            placement: PanePlacement::NewTab {
                tab: TabId::new(format!("t{}", NEXT_TAB.fetch_add(1, Ordering::Relaxed))),
                hidden: false,
            },
            new: NewPane::default(),
        })
        .unwrap();

    daemon.kill();
    until_some("the window told the daemon went stale", || {
        let heard = followed.notices.lock().unwrap();
        heard.iter().any(|n| matches!(n, Notice::Stale { .. })).then_some(())
    });
    daemon.restart();
    followed.bootstrapped(2);
    until_some("the window told it reconnected", || {
        let heard = followed.notices.lock().unwrap();
        heard.iter().any(|n| matches!(n, Notice::Reconnected)).then_some(())
    });
    let made = followed.backend.submit(&BackendIntent::CreatePane {
        placement: PanePlacement::NewTab {
            tab: TabId::new(format!("t{}", NEXT_TAB.fetch_add(1, Ordering::Relaxed))),
            hidden: false,
        },
        new: NewPane::default(),
    });
    assert!(made.is_ok(), "requests work again: {made:?}");
    drop(followed.follower);
}

#[test]
fn a_live_handoff_does_not_report_that_processes_were_replaced() {
    let mut daemon = Daemon::start_built();
    let followed = follow(&daemon);
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    followed.bootstrapped(2);
    assert!(
        !followed
            .notices
            .lock()
            .unwrap()
            .iter()
            .any(|notice| matches!(notice, Notice::ProcessesReplaced { .. }))
    );
}

/// Settings reach a daemon at connect and when they change, which is how the palette and the
/// cursor programs are told come to match the window's, and how a new pane's shell gets the
/// features the config asks for.
#[test]
fn settings_reach_the_daemon() {
    let daemon = Daemon::start_built();
    let followed = follow(&daemon);
    let settings = DaemonSettings {
        scrollback_bytes: Some(1 << 20),
        cursor: Cursor { style: Some(CursorStyle::Bar), blink: Some(false) },
        clipboard_write: ClipboardWrite::Deny,
        open_urls: OpenUrls::Deny,
        name_sessions: false,
        persist_scrollback: false,
        telemetry: TelemetrySettings { enabled: false, retain_days: 30, max_disk_mb: 16 },
        human_name: Some("Alex".to_string()),
        callsigns: CallsignSettings {
            add: vec!["milo".to_string()],
            exclude: vec!["otter".to_string()],
        },
        shell: Shell {
            mode: ShellMode::Login,
            ssh_env: Some(false),
            sudo: Some(true),
            ..Shell::default()
        },
        ..DaemonSettings::default()
    };
    followed.follower.configure(&settings);

    // Each setting is a request of its own, so the wait is for every one this test reads, not
    // for the first to land.
    let mut control = daemon.connect();
    let held = until_some("the settings to arrive", || {
        let settings = snapshot(&mut control).settings.unwrap_or_default();
        let arrived = settings.scrollback_bytes == Some(1 << 20)
            && settings.cursor.is_some()
            && settings.clipboard_write.is_some()
            && settings.open_urls.is_some()
            && settings.name_sessions.is_some()
            && settings.human_name.is_some()
            && settings.persist_scrollback.is_some()
            && settings.telemetry.is_some()
            && settings.callsign_pool.is_some()
            && settings.shell.is_some();
        arrived.then_some(settings)
    });
    let cursor = held.cursor.expect("the cursor was sent");
    assert_eq!((cursor.style(), cursor.blink), (proto::CursorStyle::Bar, Some(false)));
    assert_eq!(held.clipboard_write, Some(false), "a program is told it may not copy");
    assert_eq!(held.open_urls, Some(false), "the API must refuse new canvas URLs");
    assert_eq!(held.name_sessions, Some(false), "a pane's name is kept out of its agent's session");
    assert_eq!(held.human_name.as_deref(), Some("Alex"), "messages call the human by its name");
    assert_eq!(held.persist_scrollback, Some(false), "no pane's scrollback is saved to disk");
    assert_eq!(
        held.telemetry,
        Some(proto::SetTelemetry { enabled: false, retain_days: 30, max_disk_mb: 16 }),
        "the daemon records nothing of how it is used"
    );
    assert_eq!(
        held.callsign_pool,
        Some(proto::SetCallsignPool {
            add: vec!["milo".to_string()],
            exclude: vec!["otter".to_string()]
        }),
        "new panes are drawn from the config's callsigns"
    );
    let shell = held.shell.expect("the shell was sent");
    assert_eq!(shell.mode(), proto::ShellMode::Login);
    assert_eq!((shell.ssh_env, shell.ssh_terminfo, shell.sudo), (Some(false), None, Some(true)));
}

/// A daemon that is to hand its panes to a newer one is sent no settings, since its older code
/// would read them and its successor read them again a moment later, until it is known to stay.
#[test]
fn a_daemon_about_to_hand_over_is_configured_only_once_it_stays() {
    let daemon = Daemon::start_built();
    let instance = daemon.connect().welcome().instance;
    let followed = follow_with(Following {
        handing_over: Some(instance),
        ..crate::following(daemon.socket_path())
    });
    let settings = DaemonSettings { human_name: Some("Alex".to_string()), ..Default::default() };
    followed.follower.configure(&settings);
    // Requests on one connection are taken in order, so once this is answered, anything the
    // follower sent when it connected or was configured has been taken too.
    let control = followed.follower.connection().control().expect("the follower is connected");
    control.follow_log(None).wait(PATIENCE).expect("the daemon answers");
    let mut reading = daemon.connect();
    assert_eq!(snapshot(&mut reading).settings.unwrap_or_default().human_name, None);

    followed.follower.send_held_configuration();
    until(
        "the settings to arrive once the daemon stays",
        || {
            snapshot(&mut reading).settings.unwrap_or_default().human_name.as_deref()
                == Some("Alex")
        },
        (),
    );
}

/// A daemon from before telemetry refuses the setting, so it is not sent it.
#[test]
fn a_daemon_from_before_telemetry_is_not_sent_its_settings() {
    let daemon = Daemon::start_built();
    let before = SayingMinor(proto::version::TELEMETRY - 1);
    let relay = Relay::start(daemon.root(), daemon.socket_path(), Arc::new(before));
    let followed = follow_at(relay.socket_path(), false);
    let telemetry = TelemetrySettings { enabled: false, retain_days: 30, max_disk_mb: 16 };
    let first =
        DaemonSettings { telemetry, persist_scrollback: false, ..DaemonSettings::default() };
    followed.follower.configure(&first);
    // Sent after everything the first change sent, so once it has arrived so has all of that.
    followed
        .follower
        .configure(&DaemonSettings { human_name: Some("Alex".to_string()), ..first.clone() });

    let mut control = daemon.connect();
    let held = until_some("the second change to arrive", || {
        let settings = snapshot(&mut control).settings.unwrap_or_default();
        (settings.human_name.as_deref() == Some("Alex")).then_some(settings)
    });
    assert_eq!(held.persist_scrollback, Some(false), "what it does know was sent");
    assert_eq!(held.telemetry, None);
}

#[test]
fn a_daemon_that_speaks_1_24_is_not_sent_open_urls() {
    let daemon = Daemon::start_built();
    let before = SayingMinor(proto::version::OPEN_URLS_POLICY - 1);
    let relay = Relay::start(daemon.root(), daemon.socket_path(), Arc::new(before));
    let followed = follow_at(relay.socket_path(), false);
    followed.follower.configure(&DaemonSettings {
        open_urls: OpenUrls::Deny,
        human_name: Some("Alex".to_string()),
        ..DaemonSettings::default()
    });
    let mut control = daemon.connect();
    let held = until_some("the other settings to arrive", || {
        let settings = snapshot(&mut control).settings.unwrap_or_default();
        (settings.human_name.as_deref() == Some("Alex")).then_some(settings)
    });
    assert_eq!(held.open_urls, None);
}

/// Saving `[callsigns]` again sends the daemon the new words, and taking the table out sends it
/// back to the built-in ones.
#[test]
fn a_changed_callsign_pool_reaches_the_daemon() {
    let daemon = Daemon::start_built();
    let followed = follow(&daemon);
    let pool = |add: &str| CallsignSettings { add: vec![add.to_string()], exclude: Vec::new() };
    let mut control = daemon.connect();
    let held = |control: &mut zeno_harness::Control| {
        snapshot(control).settings.unwrap_or_default().callsign_pool
    };
    let added = |add: &str| proto::SetCallsignPool { add: vec![add.to_string()], exclude: vec![] };

    followed.follower.configure(&DaemonSettings { callsigns: pool("milo"), ..Default::default() });
    until_some("milo to arrive", || (held(&mut control) == Some(added("milo"))).then_some(()));
    followed.follower.configure(&DaemonSettings { callsigns: pool("pixel"), ..Default::default() });
    until_some("pixel to arrive", || (held(&mut control) == Some(added("pixel"))).then_some(()));
    followed.follower.configure(&DaemonSettings::default());
    until_some("the built-in words again", || held(&mut control).is_none().then_some(()));
}

#[test]
fn a_daemon_that_speaks_1_26_is_not_sent_a_callsign_pool() {
    let daemon = Daemon::start_built();
    let before = SayingMinor(proto::version::CALLSIGN_POOL - 1);
    let relay = Relay::start(daemon.root(), daemon.socket_path(), Arc::new(before));
    let followed = follow_at(relay.socket_path(), false);
    followed.follower.configure(&DaemonSettings {
        callsigns: CallsignSettings { add: vec!["milo".to_string()], exclude: Vec::new() },
        human_name: Some("Alex".to_string()),
        ..DaemonSettings::default()
    });
    let mut control = daemon.connect();
    let held = until_some("the other settings to arrive", || {
        let settings = snapshot(&mut control).settings.unwrap_or_default();
        (settings.human_name.as_deref() == Some("Alex")).then_some(settings)
    });
    assert_eq!(held.callsign_pool, None);
}

/// Stands in for a daemon that speaks an older minor of the protocol.
struct SayingMinor(u32);

impl Pump for SayingMinor {
    fn carry(&self, mut client: UnixStream, daemon: &Path) {
        let hello: proto::Hello = connection::receive(&mut client).unwrap().unwrap();
        let (mut upstream, mut welcome) =
            connection::connect(daemon, hello.kind(), "older daemon relay").unwrap();
        welcome.protocol.as_mut().unwrap().minor = self.0;
        let answer = proto::hello_answer::Answer::Welcome(welcome);
        connection::send(&mut client, &proto::HelloAnswer { answer: Some(answer) }).unwrap();
        let (mut asking, mut asked) = (client.try_clone().unwrap(), upstream.try_clone().unwrap());
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut asking, &mut asked);
            let _ = asked.shutdown(Shutdown::Both);
        });
        let _ = std::io::copy(&mut upstream, &mut client);
        let _ = client.shutdown(Shutdown::Both);
    }
}

/// A setting refused while the daemon was handing its panes over reaches it with the next
/// change, once that handoff has failed.
///
/// A daemon partway through a handoff refuses every change, and one whose handoff then fails
/// keeps the same connection, so no reconnect sends everything again. Sending only what the next
/// change differs in would leave the refused setting unsent for as long as the app runs.
#[test]
fn a_setting_refused_during_a_failed_handoff_goes_with_the_next_change() {
    let mut daemon = Daemon::start_with(
        zeno_harness::built_daemon(),
        &[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-hold,exit-before-ready")],
    );
    let followed = follow(&daemon);
    let first = DaemonSettings::default();
    followed.follower.configure(&first);
    let mut control = daemon.connect();
    until_some("the first settings to arrive", || {
        snapshot(&mut control).settings.and_then(|settings| settings.cursor)
    });

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    let refused = DaemonSettings { scrollback_bytes: Some(1 << 20), ..first };
    followed.follower.configure(&refused);
    // Answered in order on the follower's own connection, so the setting has been refused by
    // the time this is.
    let own = followed.follower.connection().control().expect("the follower is connected");
    let held = own.snapshot().wait(PATIENCE).expect("the daemon answered");
    let Some(proto::answer::Detail::Snapshot(held)) = held.detail else {
        panic!("a snapshot request was answered without one")
    };
    assert_eq!(
        held.settings.unwrap_or_default().scrollback_bytes,
        None,
        "the daemon took a setting while handing its panes over"
    );
    daemon.resume();
    let failed = daemon.finish_replacing(replacing);
    assert_ne!(failed.outcome(), proto::Outcome::Done, "the handoff was meant to fail");

    let next =
        DaemonSettings { cursor: Cursor { style: Some(CursorStyle::Bar), blink: None }, ..refused };
    followed.follower.configure(&next);
    // Each setting is sent in turn on one connection, so once the cursor is in, anything sent
    // before it is too.
    let held = until_some("the next change to arrive", || {
        let settings = snapshot(&mut control).settings.unwrap_or_default();
        let cursor = settings.cursor.as_ref().map(proto::Cursor::style);
        (cursor == Some(proto::CursorStyle::Bar)).then_some(settings)
    });
    assert_eq!(
        held.scrollback_bytes,
        Some(1 << 20),
        "the setting refused during the handoff was never sent again"
    );
}

#[test]
fn an_explicit_plugin_reload_is_retried_after_a_failed_handoff() {
    use proto::session_request::{PluginStatus, Request as S};
    use zeno_core::plugin_code::PluginCode;

    let mut daemon = Daemon::start_with(
        zeno_harness::built_daemon(),
        &[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-hold,exit-before-ready")],
    );
    let followed = follow(&daemon);
    followed.follower.configure(&DaemonSettings::default());
    let own = followed.follower.connection().control().expect("the follower is connected");
    own.snapshot().wait(PATIENCE).expect("the first settings reached the daemon");

    std::fs::write(daemon.root().join("init.lua"), "-- plugin added during handoff").unwrap();
    let edited = DaemonSettings {
        plugin_code: PluginCode::read(daemon.root(), None),
        ..DaemonSettings::default()
    };
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    let reload = followed.follower.configure_with_plugin_reload(&edited, true).unwrap();
    assert_eq!(reload.wait(PATIENCE).unwrap().outcome(), proto::Outcome::Refused);
    daemon.resume();
    assert_ne!(daemon.finish_replacing(replacing).outcome(), proto::Outcome::Done);

    followed.follower.configure(&edited);
    let answer = own
        .ask(proto::request::Service::Session(proto::SessionRequest {
            request: Some(S::PluginStatus(PluginStatus { name: "user".into() })),
        }))
        .wait(PATIENCE)
        .unwrap();
    assert!(matches!(answer.detail, Some(proto::answer::Detail::PluginStatus(report))
        if report.health() == proto::PluginHealth::Running));
}

/// A report that the window saw a pane, refused while the daemon was handing its panes over,
/// is said to have been refused, so the window can show the pane `done` again.
#[test]
fn a_refused_seen_is_reported_back() {
    let mut daemon = Daemon::start_with(
        zeno_harness::built_daemon(),
        &[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-hold,exit-before-ready")],
    );
    let followed = follow(&daemon);
    let replacing = daemon.start_replacing(None);
    daemon.paused();

    let (tell, told) = std::sync::mpsc::channel();
    let sent = followed.follower.seen(&[PaneId::new("p1seen0000")], move || {
        let _ = tell.send(());
    });
    assert!(sent, "the report was not sent");
    told.recv_timeout(PATIENCE).expect("the refusal was never reported");
    daemon.resume();
    daemon.finish_replacing(replacing);
}

/// A daemon Zeno started is in the census with what it holds and which build it is, asked of
/// it rather than read from the record.
#[test]
fn the_census_asks_each_daemon_what_it_holds() {
    let daemon = Daemon::start_built();
    let followed = follow(&daemon);
    followed
        .backend
        .submit(&BackendIntent::CreatePane {
            placement: PanePlacement::NewTab {
                tab: TabId::new(format!("t{}", NEXT_TAB.fetch_add(1, Ordering::Relaxed))),
                hidden: false,
            },
            new: NewPane::default(),
        })
        .unwrap();
    let records = daemon.root().join("records");
    let socket = daemon.socket_path().display().to_string();
    records::started(&records.display().to_string(), &socket);

    let census = records::census(&records.display().to_string(), PATIENCE);
    assert_eq!(census.len(), 1);
    assert_eq!(census[0].state, records::State::Answering);
    assert!(
        matches!(census[0].holding, records::Holding::Known { panes: 1, .. }),
        "{:?}",
        census[0].holding
    );
    assert_eq!(
        census[0].version,
        env!("CARGO_PKG_VERSION"),
        "the daemon built from this commit says its own version when dialed"
    );
}

/// A daemon that completes its handshake and then never answers the question of what it holds is
/// answering, and its holding is unknown - not zero, which would read as safe to end.
#[test]
fn a_daemon_that_cannot_say_what_it_holds_is_unknown_and_not_empty() {
    let daemon = Daemon::start_built();
    let relay = daemon.withholding_answers_where(|request| {
        matches!(
            &request.service,
            Some(proto::request::Service::Session(proto::SessionRequest {
                request: Some(proto::session_request::Request::Snapshot(_)),
            }))
        )
    });
    let records = daemon.root().join("records-unreadable").display().to_string();
    records::started(&records, &relay.socket_path().display().to_string());

    let census = records::census(&records, records::PATIENCE);

    assert_eq!(census[0].state, records::State::Answering);
    assert!(
        matches!(&census[0].holding, records::Holding::Unknown(why) if why.contains("failed")),
        "{:?}",
        census[0].holding
    );
}

/// A herdr daemon a Zeno from before zeno-daemon started is named as one while it listens,
/// and never sent zeno-daemon's handshake; once it has gone its record reads like any other.
#[test]
fn a_herdr_daemon_from_before_is_named_in_the_census() {
    let root = std::path::PathBuf::from(format!("/tmp/zeno-test/herdr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("herdr.sock");
    let records = root.join("records").display().to_string();
    let listening = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    records::started(&records, &socket.display().to_string());

    let census = records::census(&records, PATIENCE);
    assert_eq!(census[0].state, records::State::Herdr);
    assert_eq!(census[0].holding, records::Holding::NotAsked, "herdr is not asked what it holds");

    // Waited for rather than read once: a child another test forks in this moment holds a copy
    // of the listener until it execs, and the socket accepts on that copy.
    drop(listening);
    until(
        "the record to read silent once nothing listens",
        || records::census(&records, PATIENCE)[0].state == records::State::Silent,
        || format!("it reads {:?}", records::census(&records, PATIENCE)[0].state),
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A window reacts to what a daemon says by asking it for more - an empty window asks for a
/// tab - and that request's answer is read by the same connection the notice came from. So a
/// reaction asking the daemon something has to be answered, not left waiting on itself.
#[test]
fn a_reaction_to_a_notice_can_ask_the_same_daemon() {
    let daemon = Daemon::start_built();
    let mirror = Arc::new(Mutex::new(Mirror::new()));
    let backend: Arc<Mutex<Option<DaemonBackend>>> = Arc::new(Mutex::new(None));
    let (answered, answers) = std::sync::mpsc::channel();
    let asking = Arc::clone(&backend);
    let follower = Follower::start(
        crate::following(daemon.socket_path()),
        Arc::clone(&mirror),
        Arc::new(move |notice| {
            if !matches!(notice, Notice::Bootstrapped { .. }) {
                return;
            }
            let backend = until_some("the backend", || asking.lock().unwrap().take());
            let made = backend.submit(&BackendIntent::CreatePane {
                placement: PanePlacement::NewTab { tab: TabId::new("t1"), hidden: false },
                new: NewPane::default(),
            });
            let _ = answered.send(made.map(|outcome| outcome.created_tab));
        }),
    )
    .unwrap();
    *backend.lock().unwrap() = Some(DaemonBackend::new(
        follower.connection(),
        Arc::clone(&mirror),
        Arc::new(Mutex::new(Minter::new(Mint::Drawn))),
        BTreeMap::new(),
        "the test daemon".to_string(),
    ));

    let made = answers.recv_timeout(PATIENCE).unwrap();
    assert_eq!(made, Ok(Some(TabId::new("t1"))));
}

fn typed(pane: &PaneId, text: &str) -> proto::InputEvent {
    proto::InputEvent {
        sent_at_ns: None,
        pane: pane.to_string(),
        input: Some(proto::input_event::Input::Send(proto::input_event::Send {
            text: text.into(),
            enter: true,
            ..Default::default()
        })),
    }
}

/// A paste larger than the daemon reads in one message is refused here, before it can close
/// the input connection every pane on the daemon shares.
#[test]
fn a_paste_too_large_to_send_leaves_typing_working() {
    let daemon = Daemon::start_built();
    let followed = follow(&daemon);
    let made = followed.backend.submit(&BackendIntent::CreatePane {
        placement: PanePlacement::NewTab {
            tab: TabId::new(format!("t{}", NEXT_TAB.fetch_add(1, Ordering::Relaxed))),
            hidden: false,
        },
        new: NewPane::default(),
    });
    let pane = made.unwrap().created.unwrap();
    let mut control = daemon.connect();
    until_text(&mut control, pane.as_str(), "$");

    let paste = proto::InputEvent {
        sent_at_ns: None,
        pane: pane.to_string(),
        input: Some(proto::input_event::Input::Paste(proto::input_event::Paste {
            text: "x".repeat(17 << 20),
            confirmed: true,
        })),
    };
    let connection = followed.follower.connection();
    let refused = connection.send_input(paste);
    assert!(matches!(refused, Err(NotSent::TooLarge { .. })), "{refused:?}");
    connection.send_input(typed(&pane, "echo AFTER-THE-PASTE")).unwrap();
    until_text(&mut control, pane.as_str(), "AFTER-THE-PASTE\n");
}

/// Letting go of a daemon that never answers its subscribe hangs the connection up rather than
/// waiting out the subscribe's patience, since whoever lets go may be holding what every other
/// daemon's events need.
#[test]
fn letting_go_of_a_daemon_mid_connect_is_prompt() {
    let daemon = Daemon::start_built();
    let subscribing = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&subscribing);
    let relay = daemon.withholding_answers_where(move |request| {
        let subscribe = matches!(
            &request.service,
            Some(proto::request::Service::Session(proto::SessionRequest {
                request: Some(proto::session_request::Request::Subscribe(_)),
            }))
        );
        seen.fetch_or(subscribe, Ordering::Relaxed);
        subscribe
    });
    let follower = Follower::start(
        crate::following(relay.socket_path()),
        Arc::new(Mutex::new(Mirror::new())),
        Arc::new(|_| {}),
    )
    .unwrap();
    until(
        "the follower to be waiting on its subscribe",
        || subscribing.load(Ordering::Relaxed),
        (),
    );

    let started = std::time::Instant::now();
    drop(follower);
    assert!(started.elapsed() < Duration::from_secs(1), "letting go took {:?}", started.elapsed());
}

/// A window is told a daemon's panes the moment its snapshot arrives, and may send one of them
/// input then and there: a focus report, to the pane with the keyboard of a window already in
/// front. So the input connection is open before the snapshot can arrive.
///
/// With the input connection opened before the subscribe, this passes every time. Without it,
/// it is a race the send usually loses and a loaded machine can let it win: notices run on a
/// thread of their own, so nothing here holds the connect back while this sends.
#[test]
fn input_can_be_sent_as_soon_as_the_snapshot_arrives() {
    let daemon = Daemon::start_built();
    let connection = Arc::new(Mutex::new(None::<Arc<Connection>>));
    let sent = Arc::new(Mutex::new(None));
    let (reached, told) = (Arc::clone(&connection), Arc::clone(&sent));
    let notify = Arc::new(move |notice: Notice| {
        if !matches!(notice, Notice::Bootstrapped { .. }) {
            return;
        }
        let connection =
            until_some("the follower to be started", || reached.lock().unwrap().clone());
        let focus = proto::input_event::Input::Focus(proto::input_event::Focus { focused: true });
        let event =
            proto::InputEvent { pane: "p1".to_string(), input: Some(focus), sent_at_ns: None };
        *told.lock().unwrap() = Some(connection.send_input(event));
    });
    let follower = Follower::start(
        crate::following(daemon.socket_path()),
        Arc::new(Mutex::new(Mirror::new())),
        notify,
    )
    .unwrap();
    *connection.lock().unwrap() = Some(follower.connection());

    let sent = until_some("the snapshot to arrive", || *sent.lock().unwrap());
    assert_eq!(sent, Ok(()), "input sent on the snapshot's arrival was refused");
}

/// The app hands a daemon the detection manifests it was built with, at every connect, which is
/// how a fix to one reaches a daemon that is already running: the daemon keeps its panes across
/// an update, and with them the rules it started with. The daemon reads its override directory
/// again at the same moment.
#[test]
fn a_followed_daemon_is_sent_the_apps_manifests() {
    let daemon = Daemon::start_built();
    let extras = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras");
    let commands = daemon.root().join("app");
    std::fs::create_dir(&commands).unwrap();
    std::fs::write(commands.join("zeno"), "").unwrap();
    std::os::unix::fs::symlink(&extras, commands.join("extras")).unwrap();
    zeno_daemon_client::follow::ship_harnesses_beside(Some(commands));
    let _followed = follow(&daemon);

    let shipped = std::fs::read_dir(extras.join("harnesses"))
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().join("manifest.toml").is_file())
        .count();
    let log = daemon.root().join("daemon.log");
    let loaded = until_some("the daemon to load the app's manifests", || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .find(|line| {
                line.contains("\"daemon.detect.loaded\"") && !line.contains("\"from_app\":\"0\"")
            })
            .map(str::to_string)
    });
    assert!(loaded.contains(&format!("\"from_app\":\"{shipped}\"")), "{loaded}");
    assert!(
        loaded.contains("\"ignored\":\"0\""),
        "every manifest the app sent was taken: {loaded}"
    );
}

/// A first subscribe answered without the daemon's state fails the connect, which is then made
/// again: a follower with no snapshot has nothing to apply the daemon's events to, and would sit
/// on an empty picture of a daemon that answers everything else.
#[test]
fn a_first_subscribe_answered_without_state_fails_the_connect() {
    use zeno_daemon_proto::connection;

    let root = std::path::PathBuf::from(format!("/tmp/zeno-test/nostate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    // A thread per connection, as the daemon has: the input connection opens before the
    // control connection's subscribe is sent, and one thread for both would wait on itself.
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            std::thread::spawn(move || {
                let Ok(Some(hello)) = connection::receive::<proto::Hello>(&mut stream) else {
                    return;
                };
                let welcome =
                    proto::Welcome { protocol: hello.protocol, ..proto::Welcome::default() };
                let answer = proto::HelloAnswer {
                    answer: Some(proto::hello_answer::Answer::Welcome(welcome)),
                };
                if connection::send(&mut stream, &answer).is_err() {
                    return;
                }
                if hello.kind() == proto::ConnectionKind::Control
                    && let Ok(Some(request)) = connection::receive::<proto::Request>(&mut stream)
                {
                    let answer = proto::Answer {
                        id: request.id,
                        outcome: proto::Outcome::Done.into(),
                        ..proto::Answer::default()
                    };
                    let message = proto::ControlMessage {
                        message: Some(proto::control_message::Message::Answer(answer)),
                    };
                    let _ = connection::send(&mut stream, &message);
                }
                // Held open until the client hangs up, as a daemon would.
                let _ = connection::receive::<proto::Request>(&mut stream);
            });
        }
    });

    let notices = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&notices);
    let _follower = Follower::start(
        crate::following(&socket),
        Arc::new(Mutex::new(Mirror::new())),
        Arc::new(move |notice| heard.lock().unwrap().push(notice)),
    )
    .unwrap();

    let detail = until_some("the connect to fail", || {
        notices.lock().unwrap().iter().find_map(|notice| match notice {
            Notice::Stale { detail } => Some(detail.clone()),
            _ => None,
        })
    });
    assert!(detail.contains("without its state"), "the connect failed saying {detail:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// The human is homed on the machine the app runs on, so a window hears what waits for the
/// human only from the daemon there: one it reaches over ssh may have a human of its own, from
/// before a link told it otherwise, and a banner from it would be a second one.
#[test]
fn a_window_hears_of_the_human_only_from_its_own_machine() {
    use proto::msg_request::{self, Request as Asked};
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    let ask = |control: &mut zeno_harness::Control, caller: msg_request::Caller, asked| {
        let request = proto::MsgRequest { caller: Some(caller), request: Some(asked) };
        control.ask(proto::request::Service::Msg(request))
    };
    let named = |name: &str| msg_request::Caller {
        as_name: Some(name.to_string()),
        ..msg_request::Caller::default()
    };
    for (caller, name) in [(msg_request::Caller::default(), "@human"), (named("a"), "a")] {
        let join = Asked::Join(msg_request::Join {
            name: Some(name.to_string()),
            group: Some("g".to_string()),
        });
        ask(&mut control, caller, join);
    }
    let post = |body: &str| {
        Asked::Post(msg_request::Post {
            group: Some("g".to_string()),
            to: vec!["@human".to_string()],
            body: body.to_string(),
            ..Default::default()
        })
    };
    ask(&mut control, named("a"), post("before"));

    let over_ssh = follow_as(&daemon, true);
    let here = follow(&daemon);
    ask(&mut control, named("a"), post("after"));
    let notice = || here.mirror.lock().unwrap().human_notice("g").cloned();
    until(
        "the window here to hear of both",
        || notice().is_some_and(|notice| notice.count == 2),
        || format!("it heard {:?}", notice()),
    );
    let heard = over_ssh.mirror.lock().unwrap().human_notice("g").cloned();
    assert_eq!(heard, None, "a window heard of the human from a daemon over ssh");
}
