//! Does the app actually come up, and say so?
//!
//! Every part of Zeno's launch had a test except the launch. The end-to-end input check opened
//! the control socket and spawned the bridge itself, so it proved the transport while the app's
//! own wiring never ran once - and two failures reached a user through that hole: a mistyped pane
//! name gave a blank window and a silent exit, and a bare `zeno` dropped every keystroke
//! without saying so.
//!
//! These spawn the real binary against a real zeno-daemon and read the run log, which is a
//! machine-readable account of what the app did. No keyboard is needed, so they say nothing about
//! what typing does; they say the app stood up and connected the things it has to connect.
//!
//! Every test is ignored, because launching an app needs a logged-in GUI session and the default
//! gate stays offline and deterministic (`docs/testing.md`). `./dev --contract` builds the app
//! and the bundle, says where they are, and runs these one at a time. Each check leaves its run
//! log under `<ZENO_CONTRACT_ROOT>/<check>/`, because that log is what a failure is read from.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::net::TcpListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use zeno_core::composition::{Presentation, Saved, saved};
use zeno_daemon_client::{launch, responsibility};
use zeno_daemon_proto::connection;
use zeno_daemon_proto::msg_request;
use zeno_daemon_proto::request::Service;
use zeno_daemon_proto::workspace_request::{self as ask, Ask};
use zeno_daemon_proto::workspace_snapshot as wire;
use zeno_daemon_proto::{self as proto, ConnectionKind, input_event};
use zeno_harness::requests::{beside, create, expect, in_new_tab, make, snapshot};
use zeno_harness::{Daemon, Input, until, until_file, until_within};

/// The pane every check that stages its own daemon opens, named as a script talking to the daemon
/// directly would name one.
const PANE: &str = "p1";

/// What launchd gives a GUI process, which is what an app opened from the Dock, Finder or
/// Spotlight actually has. The bundle check runs with this rather than the developer's PATH:
/// with a real PATH it would pass on any machine that happens to have the right binaries on it,
/// which is exactly the state no user is in.
const LAUNCHD_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// The shell every pane here runs, stated in Zeno's config file.
///
/// Zeno's file rather than the daemon's environment, and that is the point rather than a
/// detail: the app tells its daemon which shell to run, so pinning it here sends the fixture
/// through the same translation a person's settings go through, and a launch that ended up
/// running the wrong shell fails a check rather than passing quietly. `/bin/sh` for the reason
/// the harness gives its own daemons one: nobody's dotfiles, and no first-run prompt from a
/// shell meeting an empty HOME, get to decide what a pane shows.
const SHELL_CONFIG: &str = "[shell]\ncommand = \"/bin/sh\"\nmode = \"non_login\"";

/// How long a pane whose bridge attached is given to paint.
///
/// The app itself decides when a bridge is late: after five seconds it raises a problem naming the
/// pane (`crates/zeno-seam/src/watchdog.rs`), and [`Running::until_settled`] fails on that. Nothing
/// in the app reports a bridge that attached and never painted, so only that wait ends here. A
/// launch settles in about a tenth of a second on a quiet machine, and took 0.6 s at a load of 25.
const SETTLED_WITHIN: Duration = Duration::from_secs(30);

/// How long a launch is given to say it is ready, or to log anything else a check waits on.
///
/// Far longer than the suite's `PATIENCE`, for one launch in particular: the first of a freshly
/// built app. macOS holds the first exec of a binary it has not seen while it scans it, and the
/// first launch after a build here logged nothing for 44 s on a loaded machine - after which the
/// same binary logged `app.ready` within a tenth of a second of starting. The helpers the app
/// starts are warmed instead (`warm`), but the app is the thing under test and cannot be run
/// for nothing.
const LAUNCH_PATIENCE: Duration = Duration::from_mins(2);

/// How long an app is given to exit on SIGTERM before it is killed.
const EXIT_PATIENCE: Duration = Duration::from_secs(5);

/// How long a daemon the app started is given to stop and take its panes with it.
const STOP_PATIENCE: Duration = Duration::from_secs(5);

/// The two warnings this tier cannot avoid, and must not be declared per check.
///
/// Both are about how the tier launches Zeno rather than about anything a check is doing. A
/// notification permission is granted against a bundle identifier signed by a Developer ID: a
/// binary out of `.build` has no identifier at all, and the ad-hoc signature `--bundle` applies
/// is refused outright by macOS (`docs/observations/macos-26.4.1.md`). So every check raises one
/// or the other, whichever way it launches, and no check here can ever raise neither.
///
/// Listed once because the cause is one thing. Naming them in each check's `expected` would read
/// as nine separate decisions and would quietly stop a check that genuinely wanted to assert
/// notifications work - which none can, and `a_2IneJXhwU` is where that gap is tracked.
const UNGRANTABLE_NOTIFICATIONS: [&str; 2] = ["notifications.unbundled", "notifications.refused"];

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_pane_named_at_launch_comes_up_typeable_and_painted() {
    // The whole chain: the app binds, the bridge starts, attaches, says so, and paints. Opened on
    // a pane by name, which is the argument a person has - from `zeno window`, or from the
    // pane's own `$ZENO_PANE`.
    let scratch = Scratch::new("named");
    let daemon = holding_one_pane();
    scratch.point_at(&daemon);

    let mut app = Running::start(&built_app(), &scratch, &[], &[PANE]);
    app.until_settled();
    let records = app.stop();

    expect_nothing_wrong(&records, &[]);
    expect_every_pane_painted(&records);
    let ready = expect_event(&records, "app.ready", "the app never finished launching");
    assert_eq!(
        field(ready, "typeable").as_deref(),
        Some("true"),
        "the app opened {PANE} by name and came up with nothing to type into: {ready}"
    );
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn the_app_as_it_ships_paints_every_pane() {
    // The app as it ships, which is a layout no other check here runs against.
    //
    // kan a_2Hnh3g0Y5, and the reason it reached a release. `c94ea89` moved the daemon into a
    // helper bundle under Contents/Library and dropped the copy that had been going into
    // Contents/MacOS, so a released bundle had no daemon where its bridge looked for one - and
    // every pane of the 0.3.0 cask rendered nothing. The whole suite was green over it: `./dev`
    // stages the daemon beside the SwiftPM binary, which is the one layout the old rule was right
    // about, and every other check launches that binary.
    //
    // A cold start, because what depends on the layout now is the app finding the daemon it
    // ships - binary and data directory both, in the helper bundle - and starting it. The PATH
    // matters as much as the bundle: libghostty spawns each bridge, so a bridge inherits the
    // app's environment, and an app opened by Launch Services has launchd's four directories and
    // nothing else.
    let scratch = Scratch::new("bundle");
    scratch.write_config(&format!("include = ['schedules.toml']\n{SHELL_CONFIG}"));
    let included = scratch.zeno_home().join("schedules.toml");
    let schedule = |cron: &str| {
        format!("[[schedule]]\nid = 'nightly'\ncron = '{cron}'\ncommand = ['/usr/bin/true']\n")
    };
    std::fs::write(&included, schedule("0 3 * * *")).unwrap();
    zeno_harness::write_script(
        &scratch.home().join("login-bin/zeno-contract-program"),
        "printf login-path",
    );
    std::fs::write(scratch.home().join(".zprofile"), "export PATH=\"$HOME/login-bin:$PATH\"\n")
        .unwrap();
    std::fs::write(
        scratch.zeno_home().join("init.lua"),
        r#"
zeno.action("login-path", { title = "Login PATH" }, function()
  local result = zeno.exec({ "zeno-contract-program" })
  return { text = result.stdout, stderr = result.error or result.stderr, exit = result.ok and 0 or 1 }
end)
"#,
    ).unwrap();

    let mut app = Running::start(
        &copy_of_the_bundle(&scratch),
        &scratch,
        &[("PATH", LAUNCHD_PATH), ("SHELL", "/bin/zsh")],
        &[],
    );
    app.until_settled();
    expect_login_path(&scratch);
    // While the app runs, since once it quits a daemon it spawned is launchd's child as well.
    let daemon_pid =
        of(&read_log(&app.log), "daemon.started").find_map(|record| field(record, "daemon_pid"));
    let daemon_parent = daemon_pid.as_deref().map(parent_of);
    expect_charged_to_its_own_app(daemon_pid.as_deref());
    let scheduled = || zeno(&scratch, &["schedule", "list", "--json"]);
    until(
        "the bundled app to send the included schedule",
        || scheduled().contains("0 3 * * *"),
        scheduled,
    );
    std::fs::write(&included, schedule("0 4 * * *")).unwrap();
    until(
        "the included edit to reach the daemon without an explicit reload",
        || scheduled().contains("0 4 * * *"),
        scheduled,
    );
    let records = app.stop();
    // The daemon's own log, which the app copies into this one, says `daemon.started` too.
    let started_by_app =
        of(&records, "daemon.started").filter(|record| record["process"] == "app").count();
    assert_eq!(started_by_app, 1, "reading the config again started another daemon");

    let starting = expect_event(
        &records,
        "daemon.starting",
        "the bundle's app started no daemon, so its window has no session behind it",
    );
    let binary = field(starting, "binary").unwrap_or_default();
    assert!(
        binary.contains(".app/Contents/Library/ZenoDaemon.app/Contents/MacOS/"),
        "the bundle's app started the daemon at {binary:?} rather than the one its helper bundle \
         carries. A released bundle has only that one, so this app would find no daemon to start \
         on a user's machine: check where DaemonLocation.swift looks, and where `./dev --bundle` \
         puts it."
    );
    if !has(&records, "daemon.started") {
        let refused = of(&records, "core.refused").filter_map(|record| field(record, "reason"));
        panic!(
            "the bundle's daemon at {binary} never answered, so no pane of this bundle renders \
             anything - which is what a `brew install` would produce. The app said: {:?}",
            refused.collect::<Vec<_>>()
        );
    }
    // kan a_2XJ1ie3Ep: a pane's permission prompts outlast the app only when Launch Services
    // started its daemon (docs/observations/macos-26.4.1.md, section 8).
    assert_eq!(
        field(starting, "route").as_deref(),
        Some("launch_services"),
        "the bundle's daemon was not started through Launch Services, so it runs at whatever \
         priority its caller was held to: check `route` in \
         crates/zeno-daemon-client/src/launch.rs"
    );
    assert_eq!(
        daemon_parent.as_deref(),
        Some("1"),
        "the bundle's daemon is not launchd's child while the app runs, so Launch Services did \
         not start it and macOS holds Zeno responsible for its panes"
    );
    if let Some(failed) = of(&records, "bridge.attach.failed").next() {
        panic!(
            "a bridge in the assembled bundle could not attach to its pane: {failed}. Every pane \
             of this bundle renders nothing, which is what a `brew install` would produce. Either \
             the bundle's daemon did not come up where the app told the bridge to look, or the \
             bundle's bridge speaks a different protocol from the daemon beside it."
        );
    }
    expect_nothing_wrong(&records, &[]);
    expect_every_pane_painted(&records);
    expect_no_daemon_left(&scratch);
}

/// The app in a copy of the assembled bundle, in `scratch`. The build directory can be on an external
/// drive, and macOS then asks the person at this Mac before the bundle's daemon may read it.
fn copy_of_the_bundle(scratch: &Scratch) -> PathBuf {
    let bundled = bundled_app();
    let bundle = bundled.ancestors().nth(3).expect("the app is in X.app/Contents/MacOS");
    let copy = scratch.root.join("Zeno.app");
    let copied = Command::new("ditto").arg(bundle).arg(&copy).status().expect("ditto runs");
    assert!(copied.success(), "could not copy {}", bundle.display());
    copy.join("Contents/MacOS/zeno")
}

/// By the app's own name, not the link beside it that keeps older panes' access; and to Zeno rather
/// than the helper application the daemon was opened as, or Accessibility granted to Zeno would
/// reach no pane.
fn expect_charged_to_its_own_app(daemon_pid: Option<&str>) {
    let charged = daemon_pid.and_then(|pid| responsibility::charged_to(pid.parse().ok()?));
    assert!(
        charged.as_ref().is_some_and(|app| { app.ends_with("Contents/MacOS/zeno-daemon-main") }),
        "macOS charges the bundle's panes to {charged:?} rather than to Zeno"
    );
}

fn expect_login_path(scratch: &Scratch) {
    use zeno_daemon_proto::session_request::Request as S;
    use zeno_harness::requests::session;

    let socket = proto::install::socket_path(&scratch.zeno_home());
    let mut control = zeno_harness::Control::connect(&socket);
    until_within(
        "the bundle's Lua action catalog",
        LAUNCH_PATIENCE,
        || {
            let reply = control.ask(session(S::ListPluginActions(proto::ListPluginActions {})));
            matches!(reply.answer.detail, Some(proto::answer::Detail::PluginActions(actions))
                if actions.actions.iter().any(|action| action.id == "user.login-path"))
        },
        || "the bundle never loaded init.lua".to_string(),
    );
    let request = session(S::RunPluginAction(proto::RunPluginAction {
        action: "user.login-path".into(),
        ..Default::default()
    }));
    let reply = control.ask(request);
    match reply.answer.detail {
        Some(proto::answer::Detail::PluginActionOutcome(outcome)) => {
            assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "login-path"), "{outcome:?}");
        }
        other => panic!("the bundle did not return an exec result: {other:?}"),
    }
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_bundle_macos_has_never_run_still_gets_its_daemon() {
    // kan a_2XeHOgu7M. macOS holds the first exec of every binary it has not seen while it
    // scans it, and a person's first launch after an install or an update is exactly that. The
    // daemon's start once gave up after 10 s of it, leaving a window with nothing behind it.
    //
    // A copy is a binary macOS has not seen, whatever its contents: a `ditto` copy of the debug
    // daemon took 23.5 s to print its version the first time and no time the second, at a load
    // of 16. So a fresh copy of the bundle, launched with nothing warmed, is the first launch.
    let scratch = Scratch::new("cold");
    scratch.write_config(SHELL_CONFIG);
    let app = copy_of_the_bundle(&scratch);

    let started = Instant::now();
    let mut app = Running::launch(&app, &scratch, &[("PATH", LAUNCHD_PATH)], &[]);
    app.until_settled();
    let records = app.stop();

    if !has(&records, "daemon.started") {
        let refused = of(&records, "core.refused").filter_map(|record| field(record, "reason"));
        panic!(
            "a bundle launched for the first time never reached its daemon, after {:?}, so a \
             person's first launch after installing shows a window with nothing behind it. The \
             app said: {:?}",
            started.elapsed(),
            refused.collect::<Vec<_>>()
        );
    }
    expect_nothing_wrong(&records, &["daemon.start.slow"]);
    expect_every_pane_painted(&records);
    expect_no_daemon_left(&scratch);
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn an_agents_state_reaches_the_window() {
    // The founding desideratum, end to end, against a real daemon.
    //
    // Everything below this is verified elsewhere - the fold by corpus cases, the subscription by
    // tests that attach their own daemon - and every one of those could pass with the app wired
    // up wrong. This is the only check that runs the whole chain the user does: daemon,
    // subscription, mirror, seam, window.
    //
    // The transitions come from the harness's fake agent, which the daemon detects the way it
    // detects a real one, from what the pane shows. Running a real agent would make this a test
    // of that agent's screen rather than of Zeno.
    let scratch = Scratch::new("agent-state");
    let daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create(PANE, in_new_tab("t1")));
    daemon.run_agent(PANE);
    scratch.point_at(&daemon);

    let mut app = Running::start(&built_app(), &scratch, &[], &[PANE]);
    app.until_event(
        "mirror.bootstrap",
        "the app never built a picture of the daemon, so it knows no agent states at all",
    );
    for state in [proto::AgentState::Working, proto::AgentState::Blocked, proto::AgentState::Idle] {
        daemon.set_agent_state(PANE, state);
    }
    let log = app.log.clone();
    until(
        "the window to hear the agent go working and then blocked",
        || {
            let saw = transitions(&read_log(&log));
            saw.iter().any(|to| to == "working") && saw.iter().any(|to| to == "blocked")
        },
        || {
            format!(
                "the agent changed state three times and the window logged {:?}. Every pane \
                 showing what its agent is doing is the one thing this product is for.",
                transitions(&read_log(&log))
            )
        },
    );
    app.stop();
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_split_tab_becomes_splits_all_of_them_typeable() {
    // Every pane in the tab gets a surface, a bridge and something painted into it.
    //
    // The one check that runs the whole chain for more than one pane: daemon, tree, mirror,
    // composition, view, window. Everything under it is verified against a corpus or a daemon
    // with no window, and every one of those could pass with the app wiring up one surface for a
    // tab that has three - which is the failure this exists for, because a window showing one
    // pane of three looks exactly like a session with one pane in it.
    //
    // The splits are made through the daemon rather than through Zeno's own keybinding,
    // because a key equivalent needs a focused window and this runs headless. What Zeno's side
    // of that does is asserted in the seam's own tests against a real daemon.
    let scratch = Scratch::new("splits");
    let daemon = holding_one_pane();
    let mut control = daemon.connect();
    make(&mut control, create("p2", beside(PANE, proto::Side::Right)));
    make(&mut control, create("p3", beside(PANE, proto::Side::Down)));
    // A second tab, whose pane no region will show. Nothing below renders it, which is the
    // point: it is the pane the roster exists for, and the one a window alone loses.
    make(&mut control, create("p4", in_new_tab("t2")));
    let held = snapshot(&mut control);
    let tab: BTreeSet<String> = held
        .tabs
        .iter()
        .find(|tab| tab.tab == "t1")
        .and_then(|tab| tab.root.as_ref())
        .map(leaves)
        .unwrap_or_default();
    assert_eq!(tab.len(), 3, "the daemon was asked for three panes in t1 and holds {held:?}");
    assert_eq!(held.panes.len(), 4, "the daemon was asked for four panes and holds {held:?}");
    scratch.point_at(&daemon);

    let mut app = Running::start(&built_app(), &scratch, &[], &[PANE]);
    app.until_settled();
    let records = app.stop();

    expect_nothing_wrong(&records, &[]);
    expect_every_pane_painted(&records);

    // Asserted against the daemon's own tree, because the daemon is the oracle for "the tab
    // holds three panes", and the view published by the core is one of the things under test.
    let surfaced = values(&records, "surface.create", "pane");
    let typeable = values(&records, "pane.typeable", "pane");
    let painted = painted(&records);
    for (what, got) in
        [("built a surface for", &surfaced), ("heard a bridge attach for", &typeable)]
    {
        let missing: Vec<&String> = tab.difference(got).collect();
        assert!(
            missing.is_empty(),
            "the tab holds {tab:?} and the window {what} only {got:?}. {missing:?} are invisible \
             or deaf - which is the whole product."
        );
    }
    let unpainted: Vec<&String> = tab.difference(&painted).collect();
    assert!(unpainted.is_empty(), "{unpainted:?} never painted, so they render empty");

    // The tree, not just the count: three panes arranged flat and three panes nested are the
    // same number and a different window.
    let tree = of(&records, "view.published").last().and_then(|view| field(view, "tree"));
    let tree = tree.unwrap_or_default();
    assert!(
        tree.contains("columns(") && tree.contains("rows("),
        "the tab was split right and then down, and the core published {tree:?}. A tree with one \
         axis in it means the reconstruction collapsed a level."
    );

    // The roster, which is the half of "every agent at a glance" a window cannot carry: the
    // fourth pane is in a tab no region shows, so nothing on screen says anything about it.
    // Counts rather than names because these two discriminate on their own - four panes with
    // three of them showing is the arrangement, and any other pair means the roster is
    // describing a different session from the one the daemon holds.
    let roster = of(&records, "roster.received").last().unwrap_or_else(|| {
        panic!(
            "the window was never handed a roster, so nothing lists the panes no region is \
             showing - which is exactly the pane most likely to have finished unnoticed"
        )
    });
    let counts = (field(roster, "panes"), field(roster, "on_screen"));
    assert_eq!(
        counts,
        (Some("4".to_string()), Some("3".to_string())),
        "the daemon holds four panes with three of them on screen, and the window was handed \
         {roster}. A roster that agrees with the window instead of with the session lists \
         nothing worth surfacing."
    );
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_pane_that_does_not_exist_says_why() {
    // A pane that does not exist must say so rather than showing a blank window.
    //
    // A well-formed name for a pane nobody holds, because that is the mistake somebody makes: a
    // name copied from a window that has since closed the pane, or from another machine's notes.
    let scratch = Scratch::new("bad-pane");
    let daemon = holding_one_pane();
    scratch.point_at(&daemon);

    let mut app = Running::start(&built_app(), &scratch, &[], &["p1w3r07bsd"]);
    app.until_ready();
    let records = app.stop();

    // The one refusal this is about, and nothing else. A second unrelated warning here would be
    // a real finding hiding inside a check whose whole subject is a refusal.
    expect_nothing_wrong(&records, &["core.refused"]);
    let refused = expect_event(
        &records,
        "core.refused",
        "a mistyped pane name was silent, which is how it reached a user as an empty window",
    );
    assert_eq!(
        field(refused, "request").as_deref(),
        Some("attach_pane"),
        "something other than the attach was refused: {refused}"
    );
    // The name the user typed, so the log answers "which pane" without them running it again.
    assert!(
        field(refused, "reason").is_some_and(|reason| reason.contains("p1w3r07bsd")),
        "the refusal did not name the pane that was asked for: {refused}"
    );
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_bare_launch_opens_a_usable_window() {
    // A bare `zeno` opens a usable window, which is what double-clicking sends.
    //
    // It used to render the user's shell and drop every keystroke, because the only way in was
    // to know a pane's name and pass it. This is the check that the ordinary way to open the app
    // is the ordinary way to open the app.
    let scratch = Scratch::new("bare");
    let daemon = holding_one_pane();
    scratch.point_at(&daemon);

    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_settled();
    let records = app.stop();

    expect_nothing_wrong(&records, &[]);
    expect_every_pane_painted(&records);
    let ready = expect_event(&records, "app.ready", "the app never finished launching");
    assert_eq!(
        field(ready, "typeable").as_deref(),
        Some("true"),
        "a bare `zeno` came up with nothing to type into, so double-clicking the app gives a \
         window that ignores the keyboard: {ready}"
    );
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_canvas_renders_and_updates_while_hidden() {
    let scratch = Scratch::new("canvas");
    let daemon = holding_one_pane();
    scratch.point_at_with(&daemon, "canvas_policy = \"offline\"");
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback listener opens");
    listener.set_nonblocking(true).expect("the listener can be checked without waiting");
    let address = listener.local_addr().expect("the loopback listener has a port");

    let first = scratch.root.join("canvas.md");
    let second = scratch.root.join("replacement.html");
    let html = format!(
        r#"<!doctype html>
        <html><head><title>Second</title></head><body>
        <p>Second page</p>
        <img src="http://{address}/image.png" alt="external image">
        <svg width="32" height="32"><image href="http://{address}/svg.png"
          width="32" height="32"/></svg>
        </body></html>"#
    );
    std::fs::write(&first, "# Canvas\n\nThis is the first page.\n").unwrap();
    std::fs::write(&second, &html).unwrap();

    let mut app = Running::start(&built_app(), &scratch, &[], &[PANE]);
    app.until_settled();
    let canvas = zeno(
        &scratch,
        &["canvas", "open", first.to_str().unwrap(), "--pane", PANE, "--title", "First", "--focus"],
    );
    app.until_event("canvas.loaded", "WebKit never finished loading the canvas opened by the CLI");
    let records = read_log(&app.log);
    let load = expect_event(&records, "canvas.loaded", "the canvas did not render");
    assert_eq!(field(load, "revision").as_deref(), Some("1"), "{load}");
    let id = field(load, "pane").expect("canvas.loaded names the canvas");

    let expect_on_screen = |count| {
        until(
            &format!("the shell to apply a roster with {count} panes on screen"),
            || {
                of(&read_log(&app.log), "roster.received")
                    .last()
                    .is_some_and(|roster| field(roster, "on_screen").as_deref() == Some(count))
            },
            || events_seen(&read_log(&app.log)),
        );
    };
    expect_on_screen("2");
    zeno(&scratch, &["pane", "hide", "--pane", &canvas]);
    expect_on_screen("1");
    zeno(
        &scratch,
        &["canvas", "write", second.to_str().unwrap(), "--pane", &canvas, "--title", "Second"],
    );
    let no_requests = || {
        assert_eq!(
            listener
                .accept()
                .expect_err("a canvas image connected to the loopback listener")
                .kind(),
            ErrorKind::WouldBlock,
            "the listener must be able to report a connection"
        );
    };
    let replacement = |load: &Value| {
        field(load, "pane").as_deref() == Some(&id)
            && field(load, "revision").as_deref() == Some("2")
    };
    until(
        "WebKit to load the replacement canvas while it is hidden",
        || {
            no_requests();
            of(&read_log(&app.log), "canvas.loaded").any(replacement)
        },
        || events_seen(&read_log(&app.log)),
    );
    zeno(&scratch, &["pane", "show", "--pane", &canvas, "--focus"]);
    until(
        "the restored canvas to hold the shell's keyboard",
        || {
            of(&read_log(&app.log), "view.received")
                .last()
                .is_some_and(|view| field(view, "keyboard").as_deref() == Some(&id))
        },
        || events_seen(&read_log(&app.log)),
    );
    let records = app.stop();
    no_requests();
    let load = of(&records, "canvas.loaded").find(|load| replacement(load)).unwrap();
    assert_eq!(
        field(load, "bytes"),
        Some(html.len().to_string()),
        "the shell fetched a different HTML document than the one written by the CLI"
    );
    assert!(
        !values(&records, "surface.create", "pane").contains(&id),
        "the canvas started a terminal surface"
    );
    expect_nothing_wrong(&records, &[]);
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_clean_machine_gets_a_daemon_and_a_tab() {
    // No daemon, no config naming one, nothing: the app has to produce a window anyway.
    //
    // The first launch on a machine, and the reason Zeno carries a daemon at all. Nothing is
    // running, nothing names a socket, and the app has to start its own daemon, ask it for a
    // tab, and end up with a pane somebody can type into. Every other check here but the
    // bundle's is handed a daemon that already exists.
    //
    // Stopped afterwards, since the whole point of the daemon is that it outlives the app.
    let scratch = Scratch::new("cold");
    scratch.write_config(SHELL_CONFIG);

    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_settled();
    let records = app.stop();

    expect_nothing_wrong(&records, &[]);
    expect_every_pane_painted(&records);
    expect_event(
        &records,
        "daemon.started",
        "no daemon was started, so a first launch on a clean machine shows nothing",
    );
    expect_event(
        &records,
        "tab.first.creating",
        "a daemon was started and never asked for a tab, so the window is empty",
    );
    let ready = expect_event(&records, "app.ready", "the app never finished launching");
    assert_eq!(
        field(ready, "typeable").as_deref(),
        Some("true"),
        "a cold start produced a window with nothing to type into - the daemon started, but no \
         pane reached the keyboard: {ready}"
    );
    let socket = proto::install::socket_path(&scratch.zeno_home());
    assert!(
        answers(&socket),
        "the daemon does not answer on Zeno's own socket at {}, which is where every later \
         launch will look for it - so the next window would start a second one",
        socket.display()
    );

    // And Zeno wrote down the daemon it started, which is what `zeno daemons` reads back.
    // Only a real launch takes this path - every other check points Zeno at a daemon somebody
    // else started, and an adopted daemon is deliberately not written down.
    let records_directory = scratch.zeno_home().join("state/daemons");
    let written = std::fs::read_dir(&records_directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .any(|record| record.contains(&*socket.to_string_lossy()));
    assert!(
        written,
        "the app started a daemon on {} and wrote no record of it under {}. Impact: `zeno \
         daemons` cannot name the daemon Zeno started, which is the whole of what makes ending \
         a stray one safe - the process holding somebody's live agent looks exactly like the \
         nineteen that hold nothing.",
        socket.display(),
        records_directory.display()
    );
    expect_no_daemon_left(&scratch);
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_pane_can_drive_the_window_it_is_drawn_in() {
    // A program inside a pane runs `zeno` and is answered by the window it is drawn in.
    //
    // Three things have to be true at once and each is invisible on its own: the app has to put
    // a link to its CLI in `~/.zeno/bin`, the daemon it starts has to carry that directory on
    // the PATH it hands every pane, and the pane has to be handed `ZENO_PANE` and
    // `ZENO_SOCKET` in the request that made it. Every one has a test of its own; nothing but
    // this says they meet.
    //
    // A cold start, because only a daemon Zeno started gets that PATH. The text is typed
    // through the daemon rather than through Zeno's own endpoint, so what is being proved is
    // the pane's own environment rather than a path this test already knows.
    let scratch = Scratch::new("driving");
    scratch.write_config(SHELL_CONFIG);
    let answered = scratch.root.join("answered.txt");
    // A file of its own, and written first. `answered` is read as soon as it is non-empty, so
    // every line of it is written aside and renamed into place in one step: a second command
    // appending to it was a race this check lost roughly one run in three - measured, by adding
    // one.
    let census = scratch.root.join("census.txt");

    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_ready();

    let link = scratch.zeno_home().join("bin/zeno");
    assert!(
        link.exists(),
        "the app put no zeno command at {}, so no pane can run one. A build stages the CLI \
         beside the app - try `./dev -b`.",
        link.display()
    );
    let socket = proto::install::socket_path(&scratch.zeno_home());
    let held = snapshot(&mut zeno_harness::Control::connect(&socket));
    let [pane] = held.panes.as_slice() else {
        panic!("a cold start should leave one pane to type into, and left {:?}", held.panes);
    };

    // Written to a file rather than read off the pane's screen: a grid wraps at its width and
    // carries the shell's own echo of the command, so reading one cannot tell an answer from the
    // question.
    let text = format!(
        "zeno daemons > {census} 2>&1; \
         {{ zeno window; echo \"$ZENO_PANE $ZENO_CALLSIGN\"; }} > {answered}.part 2>&1; \
         mv {answered}.part {answered}",
        census = census.display(),
        answered = answered.display()
    );
    Input::connect(&socket).send(
        &pane.pane,
        input_event::Input::Send(input_event::Send { text, enter: true, ..Default::default() }),
    );
    until_file(&answered, "a pane to answer what `zeno window` said");
    app.stop();

    let said = std::fs::read_to_string(&answered).unwrap_or_default();
    assert!(
        said.contains("connected"),
        "a pane ran `zeno window` and did not get a window back, so nothing running in a pane \
         can drive the window it is in. It got:\n{said}"
    );
    let last = said.trim().lines().last().unwrap_or_default();
    let (named, callsign) = last.split_once(' ').unwrap_or((last, ""));
    assert_eq!(
        named, pane.pane,
        "the pane read $ZENO_PANE as {named:?} and the daemon calls it {:?}, so a program inside \
         it cannot say which pane it is and every command it sends would act on whichever pane \
         the keyboard happens to be on",
        pane.pane
    );
    assert_eq!(
        Some(callsign),
        pane.callsign.as_deref(),
        "the pane read $ZENO_CALLSIGN as {callsign:?} and the daemon drew it {:?}, so an agent \
         in it would tell others a name that reaches some other pane, or none",
        pane.callsign
    );
    assert!(
        said.lines().rev().skip(1).any(|line| line.split_whitespace().any(|word| word == callsign)),
        "the window did not list {callsign}, the callsign of the pane that asked - so a pane's own \
         name is not one the window answers to. It said:\n{said}"
    );

    // And the other half of the same question, from the same pane: `zeno window` says what this
    // window is attached to, `zeno daemons` says what is on the machine. Only a cold start can
    // prove this one, because only a daemon Zeno started is written down.
    let counted = std::fs::read_to_string(&census).unwrap_or_default();
    assert!(
        counted.contains(&*socket.to_string_lossy()),
        "a pane ran `zeno daemons` and did not get back the daemon this window started at {}, \
         so nothing running in a pane can find out what is on this machine before ending \
         something. It got:\n{counted}",
        socket.display()
    );
    expect_no_daemon_left(&scratch);
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_message_for_the_human_raises_zenos_own_banner() {
    // A message that wakes the human reaches the real app's banner: the daemon's notice, the
    // core fetching the message from the group's log as the human, and the shell being told
    // (mip/0009-group-conversation.md, section 5; Fencil: zeno-own-message-ui). The seam's suite
    // proves each step against a
    // daemon with no app; this proves they meet in the app a person runs.
    let scratch = Scratch::new("banner");
    scratch.write_config(SHELL_CONFIG);
    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_ready();

    let socket = proto::install::socket_path(&scratch.zeno_home());
    let mut control = zeno_harness::Control::connect(&socket);
    let caller = |name: Option<&str>| msg_request::Caller {
        as_name: name.map(str::to_string),
        ..msg_request::Caller::default()
    };
    let ask = |caller: msg_request::Caller, asked: msg_request::Request| {
        Service::Msg(proto::MsgRequest { caller: Some(caller), request: Some(asked) })
    };
    for (who, name) in [(None, "@human"), (Some("reviewer"), "reviewer")] {
        let join = msg_request::Request::Join(msg_request::Join {
            name: Some(name.to_string()),
            group: Some("review".to_string()),
        });
        expect(&mut control, ask(caller(who), join), proto::Outcome::Done);
    }
    let post = msg_request::Request::Post(msg_request::Post {
        group: Some("review".to_string()),
        to: vec!["@human".to_string()],
        body: "can you run the **contract** tier?".to_string(),
        ..Default::default()
    });
    expect(&mut control, ask(caller(Some("reviewer")), post), proto::Outcome::Done);

    app.until_event(
        "banners.received",
        "a message woke the human and the shell was never told of a banner for it",
    );
    let records = app.stop();
    let shown = expect_event(
        &records,
        "banner.shown",
        "a message woke the human and the core raised no banner for it",
    );
    assert_eq!(
        field(shown, "group").as_deref(),
        Some("review"),
        "the banner is not review's: {shown}"
    );
    expect_no_daemon_left(&scratch);
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_group_conversation_opens_beside_the_terminal_and_returns_focus_when_closed() {
    let scratch = Scratch::new("conversation");
    scratch.write_config(SHELL_CONFIG);
    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_settled();

    let socket = proto::install::socket_path(&scratch.zeno_home());
    let mut control = zeno_harness::Control::connect(&socket);
    let before = snapshot(&mut control);
    let [terminal] = before.panes.as_slice() else {
        panic!("a clean launch should start one terminal, and opened {:?}", before.panes);
    };
    let caller = |name: Option<&str>| msg_request::Caller {
        as_name: name.map(str::to_string),
        ..msg_request::Caller::default()
    };
    let ask = |caller: msg_request::Caller, asked: msg_request::Request| {
        Service::Msg(proto::MsgRequest { caller: Some(caller), request: Some(asked) })
    };
    for (who, name) in [(None, "@human"), (Some("reviewer"), "reviewer")] {
        let join = msg_request::Request::Join(msg_request::Join {
            name: Some(name.to_string()),
            group: Some("review".to_string()),
        });
        expect(&mut control, ask(caller(who), join), proto::Outcome::Done);
    }
    let post = msg_request::Request::Post(msg_request::Post {
        group: Some("review".to_string()),
        to: vec!["@human".to_string()],
        body: "is the **contract** tier green?".to_string(),
        ..Default::default()
    });
    expect(&mut control, ask(caller(Some("reviewer")), post), proto::Outcome::Done);
    app.until_event("groups.received", "the window never heard that the human is in review");

    let opened: Value =
        serde_json::from_str(&zeno(&scratch, &["msg", "open", "--group", "review", "--json"]))
            .expect("`zeno msg open --json` answers JSON");
    let window = opened["window"].as_str().expect("msg open names the window").to_string();
    let conversation = opened["pane"].as_str().expect("msg open names the conversation pane");
    let described: Value =
        serde_json::from_str(&zeno(&scratch, &["--window", &window, "window", "--json"]))
            .expect("`zeno window --json` answers JSON");
    let Some([first, second]) = described["panes"].as_array().map(Vec::as_slice) else {
        panic!("expected a terminal and a conversation: {described}");
    };
    assert_eq!(first["pane"], terminal.pane);
    assert_eq!(second["pane"], conversation);
    assert_eq!(first["tab"], second["tab"]);
    assert_eq!(second["conversation"]["group"], "review");
    assert_eq!(second["keyboard"], true);

    let log = app.log.clone();
    until_within(
        "the window to receive the thread and focus its conversation pane",
        LAUNCH_PATIENCE,
        || {
            let records = read_log(&log);
            of(&records, "conversation.received").any(|record| {
                field(record, "group").as_deref() == Some("review")
                    && field(record, "rows").and_then(|rows| rows.parse::<u32>().ok()) > Some(0)
            }) && of(&records, "view.received")
                .any(|record| field(record, "keyboard").as_deref() == Some(conversation))
        },
        || events_seen(&read_log(&log)),
    );
    let before_close = read_log(&log).len();
    zeno(&scratch, &["--window", &window, "msg", "close"]);
    until_within(
        "the window to return the keyboard to the terminal",
        LAUNCH_PATIENCE,
        || {
            let records = read_log(&log);
            of(&records[before_close..], "view.received")
                .any(|record| field(record, "keyboard").as_deref() == Some(terminal.pane.as_str()))
        },
        || events_seen(&read_log(&log)),
    );
    app.stop();
    expect_no_daemon_left(&scratch);
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_refused_config_opens_the_roster_it_would_have_had_nowhere_to_appear_in() {
    // A window that comes back with the roster closed still shows what is wrong with it.
    //
    // The launch-ordering bug of 2026-08-17, and the reason this check exists rather than a unit
    // one. Both layers were tested and correct alone: `Problems::has_error` had its cases and
    // `restore_presentation` had its own reasoning. Nothing owned the ORDER, so an error raised
    // during startup read `session.presentation` to decide whether to open the roster, and
    // `open()` replaced the whole of that a moment later with the saved arrangement. A window
    // that came back with the roster closed and a broken config therefore opened nothing,
    // silently - which is the exact failure the feature exists to prevent - and twenty-one tests
    // were green over it.
    //
    // Both halves have to be staged for it to bite, which is why nothing smaller catches it: a
    // config that will not parse, AND a saved arrangement with the roster closed.
    let scratch = Scratch::new("problems");
    // Unreadable in a way the parser names, rather than unreadable as a file: the point is a
    // refusal that reaches the roster, and a missing file is not a refusal at all. Before the
    // [shell] table, not after it: a bare key following a table header belongs to that table, so
    // appending this would refuse the file for an unknown key in [shell] rather than for the
    // value it names - the check would still pass, about something else.
    scratch.write_config(&format!("resize_step = \"20\"\n\n{SHELL_CONFIG}"));
    // The other half: a window remembered with the roster put away. Without this the roster is
    // open anyway and the bug cannot show.
    //
    // Written by the app's own writer, because a saved arrangement it refuses is one it ignores:
    // the window then opens as a first launch, whose roster is open, and the half this check is
    // staging is gone. A fixture that typed the format's version once went stale nine commits
    // later and staged nothing for weeks (kan a_2HSZuuZp4). `composition.restore.failed` is not
    // in the expected list below and must never be added, because a run that declares it is a
    // run asserting nothing.
    let closed =
        Saved { presentation: Presentation::default().with_sidebar(false), ..Saved::default() };
    // In this install's own state directory, which is where the app looks for its windows.
    let windows = scratch.zeno_home().join("state").join(proto::install::INSTALL).join("windows");
    std::fs::create_dir_all(&windows).expect("the check can make its arrangements directory");
    std::fs::write(windows.join("window-1.toml"), saved::to_toml(&closed))
        .expect("the check can write the arrangement it stages");

    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_settled();
    let records = app.stop();

    // The refusal is the fixture here, so it is declared, and so is the same refusal from the
    // read that follows once the app watches the file. Anything else wrong is a real finding and
    // still fails.
    expect_nothing_wrong(
        &records,
        &["config.refused", "config.unreadable", "config.reload.refused"],
    );
    let opened = expect_event(
        &records,
        "problems.sidebar.opened",
        "a broken config raised no roster, so the one thing that tells somebody their settings \
         were refused never appeared - which is what shipped on 2026-08-17",
    );
    assert!(field(opened, "impact").is_some(), "the record does not say what it cost: {opened}");
    // And the window is still a window. Opening the roster over a refused config must not come
    // at the price of the panes, which is the other way this could be "fixed".
    expect_every_pane_painted(&records);
    let ready = expect_event(&records, "app.ready", "the app never finished launching");
    assert_eq!(
        field(ready, "typeable").as_deref(),
        Some("true"),
        "a refused config left a window with nothing to type into - the settings are meant to be \
         ignored, not the session: {ready}"
    );
    expect_no_daemon_left(&scratch);
}

/// Where each check keeps its home and its log, which `./dev --contract` names per checkout:
/// two checkouts running the tier at once would otherwise delete each other's homes and stop
/// each other's daemons. Short, because a socket path has to fit `sockaddr_un.sun_path` and the
/// app binds its daemon's socket and every pane's link under here.
#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_second_window_opens_in_the_same_app() {
    // `zeno window new` with the app running opens a window in that app rather than starting
    // another one (mip/0006-one-process.md, Fencil: one-process-for-all-windows,
    // window-routing-in-protobuf-and-one-socket): one process, one command socket, two windows.
    let scratch = Scratch::new("two-windows");
    let daemon = holding_one_pane();
    scratch.point_at(&daemon);

    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_settled();
    let opened = zeno(&scratch, &["window", "new", "--daemon", "local"]);
    zeno(&scratch, &["--window", &opened, "tab", "rename", "Window Management Demo"]);
    app.until_windows_opened(2);
    // Every pane painted before the quit, so a bridge still attaching is not ended mid-way.
    app.until_settled();
    let records = app.stop();

    assert_eq!(opened, "window-2", "`zeno window new` did not name the window it opened");
    expect_nothing_wrong(&records, &[]);
    let pids = values(&records, "window.opened", "pid");
    assert_eq!(
        pids.len(),
        1,
        "the two windows opened in different processes ({pids:?}), so a second window is still a \
         second app"
    );
    let sockets: Vec<PathBuf> = std::fs::read_dir(scratch.zeno_home().join("state"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "sock"))
        .collect();
    assert!(sockets.len() <= 1, "more than one app listened for commands: {sockets:?}");
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_window_closed_by_name_reopens_on_its_own_tabs() {
    // `zeno window close` closes a window as its close button does, inside the one app: it is
    // listed closed, keeps its tabs, and `zeno window reopen` brings it back onto them.
    let scratch = Scratch::new("close-reopen");
    let daemon = holding_one_pane();
    scratch.point_at(&daemon);

    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_settled();
    zeno(&scratch, &["window", "new"]);
    app.until_windows_opened(2);
    app.until_settled();
    let tabs_before = tabs_of(&scratch, "window-2");

    let closed = zeno(&scratch, &["window", "close", "window-2"]);
    let listed = zeno(&scratch, &["window", "list", "--closed"]);
    let reopened = zeno(&scratch, &["window", "reopen", "window-2"]);
    app.until_windows_opened(3);
    app.until_settled();
    let tabs_after = tabs_of(&scratch, "window-2");
    let records = app.stop();

    assert_eq!(closed, "window-2", "`zeno window close` did not name the window it closed");
    assert!(listed.contains("window-2"), "the closed window is not listed closed: {listed}");
    assert_eq!(reopened, "window-2");
    assert!(!tabs_before.is_empty(), "window-2 held no tab to keep");
    assert_eq!(tabs_after, tabs_before, "window-2 did not come back onto the tabs it kept");
    expect_nothing_wrong(&records, &[]);
    expect_event(&records, "window.closed", "the core never heard window-2 close");
    let pids = values(&records, "window.opened", "pid");
    assert_eq!(pids.len(), 1, "a window opened in another process: {pids:?}");
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn the_daemons_workspace_and_the_real_windows_follow_each_other() {
    // The workstation's daemon keeps which windows there are, what each shows and where each
    // sits. A window opened in the app appears there, and a change made there by anything else
    // moves the real window, changes its tab, or opens a window.
    let scratch = Scratch::new("workspace");
    let daemon = holding_one_pane();
    scratch.point_at(&daemon);

    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_settled();
    zeno(&scratch, &["window", "new"]);
    app.until_windows_opened(2);
    app.until_settled();
    let mut control = daemon.connect();
    until_workspace(&mut control, "both windows to be open in the daemon's workspace", |held| {
        ["window-1", "window-2"]
            .iter()
            .all(|name| held.windows.iter().any(|window| window.window_id == *name && window.open))
    });

    // Something other than the app shows window-1's first tab again.
    zeno(&scratch, &["--window", "window-1", "tab", "new", "--focus"]);
    until("window-1 to hold two tabs", || tabs_of(&scratch, "window-1").len() == 2, String::new);
    let first = tabs_of(&scratch, "window-1").remove(0);
    until_workspace(&mut control, "the daemon to have window-1 on its second tab", |held| {
        held.windows.iter().any(|window| {
            window.window_id == "window-1"
                && window.tabs.len() == 2
                && window.active_tab.as_ref().is_some_and(|tab| *tab != first)
        })
    });
    change_workspace(
        &mut control,
        Ask::ShowTab(ask::ShowTab { window_id: "window-1".to_string(), tab: first.clone() }),
    );
    until(
        "window-1 to show the tab the daemon named",
        || tab_on_screen(&scratch, "window-1").as_deref() == Some(first.as_str()),
        || format!("it shows {:?}", tab_on_screen(&scratch, "window-1")),
    );

    // Something else moves window-1, to a place on the primary display.
    change_workspace(&mut control, Ask::SetFrame(set_frame("window-1", 120.0, 140.0)));
    let log = scratch.log();
    let applied = |window: &str| {
        of(&read_log(&log), "window.frame.applied")
            .filter(|record| field(record, "window").as_deref() == Some(window))
            .filter_map(|record| field(record, "frame"))
            .next_back()
    };
    until("the real window-1 to be moved", || applied("window-1").is_some(), String::new);

    // And window-2 to a place on no display. The real window is put on a display that is
    // there, and the daemon keeps the frame it was given.
    change_workspace(&mut control, Ask::SetFrame(set_frame("window-2", 90_000.0, 90_000.0)));
    until("the real window-2 to be moved", || applied("window-2").is_some(), String::new);
    let fitted = applied("window-2").expect("just waited for it");
    assert!(!fitted.starts_with("90000,"), "window-2 was put off every display: {fitted}");
    let held = workspace(&mut control);
    let recorded = held
        .windows
        .iter()
        .find(|window| window.window_id == "window-2")
        .and_then(|window| window.presentation.as_ref())
        .and_then(|presentation| presentation.frame);
    assert_eq!(
        recorded.map(|frame| (frame.x_points, frame.y_points)),
        Some((90_000.0, 90_000.0)),
        "the fit replaced the frame the daemon was given"
    );

    // A window made at the daemon is a window the app opens.
    change_workspace(
        &mut control,
        Ask::PutWindow(ask::PutWindow {
            window: Some(wire::Window {
                window_id: "studio".to_string(),
                presentation: Some(wire::Presentation {
                    sidebar: true,
                    sidebar_width_points: 260.0,
                    ..wire::Presentation::default()
                }),
                open: true,
                ..wire::Window::default()
            }),
        }),
    );
    app.until_windows_opened(3);
    app.until_settled();
    let listed = zeno(&scratch, &["window", "list"]);
    let records = app.stop();

    assert!(listed.contains("studio"), "the window made at the daemon is not listed: {listed}");
    expect_nothing_wrong(&records, &[]);
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_window_float_stays_above_a_tab_switch_and_toggles_minimized() {
    // A pane floated over its window is kept by two daemons' accounts, which here are one
    // daemon's: its place in the window and its own mark. The place is made at the daemon, as
    // a plugin would make it, and the app completes the other half and draws the pane.
    let scratch = Scratch::new("window-float");
    let daemon = holding_one_pane();
    scratch.point_at(&daemon);
    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_settled();
    let mut control = daemon.connect();

    let callsign = zeno(&scratch, &["--window", "window-1", "pane", "new", "--down"]);
    let made =
        || panes_of(&scratch).into_iter().find(|pane| pane["callsign"].as_str() == Some(&callsign));
    until("the window to list the new pane", || made().is_some(), String::new);
    let pane = made().expect("just waited for it");
    let (id, machine) = (text(&pane["pane"]), text(&pane["daemon"]));
    change_workspace(
        &mut control,
        Ask::PutFloat(ask::PutFloat {
            window_id: "window-1".to_string(),
            daemon: machine.clone(),
            pane_id: id.clone(),
            bounds: Some(proto::FloatingBounds {
                x_fraction: 0.25,
                y_fraction: 0.25,
                width_fraction: 0.5,
                height_fraction: 0.5,
            }),
            minimized: false,
            above_rev: 0,
        }),
    );
    let floating = || panes_of(&scratch).into_iter().find(|pane| pane["pane"] == id.as_str());
    let drawn = |minimized: bool| {
        floating().is_some_and(|pane| {
            pane["layout"] == "window_float"
                && pane["floating"]["minimized"] == minimized
                && pane["on_screen"] == !minimized
        })
    };
    until("the pane to float over its window", || drawn(false), || format!("{:?}", floating()));

    let before = tab_on_screen(&scratch, "window-1");
    zeno(&scratch, &["--window", "window-1", "tab", "new", "--focus"]);
    until(
        "the window to show its new tab",
        || tab_on_screen(&scratch, "window-1") != before,
        String::new,
    );
    app.until_settled();
    assert!(drawn(false), "the pane left the screen with its tab: {:?}", floating());

    let minimize = |control: &mut zeno_harness::Control, minimized: bool| {
        change_workspace(
            control,
            Ask::SetFloat(ask::SetFloat {
                daemon: machine.clone(),
                pane_id: id.clone(),
                change: Some(ask::set_float::Change::Minimized(minimized)),
            }),
        );
    };
    minimize(&mut control, true);
    until("the pane to be minimized", || drawn(true), || format!("{:?}", floating()));
    minimize(&mut control, false);
    until("the pane to be restored", || drawn(false), || format!("{:?}", floating()));
    let records = app.stop();

    expect_nothing_wrong(&records, &[]);
}

/// The panes a window lists, as `zeno window --json` gives them.
fn panes_of(scratch: &Scratch) -> Vec<Value> {
    let answer: Value =
        serde_json::from_str(&zeno(scratch, &["--window", "window-1", "window", "--json"]))
            .expect("`zeno window --json` answers JSON");
    answer["panes"].as_array().cloned().unwrap_or_default()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// The workspace the daemon holds, or an empty one while it keeps none.
fn workspace(control: &mut zeno_harness::Control) -> proto::WorkspaceSnapshot {
    let asked = control.ask(Service::Session(proto::SessionRequest {
        request: Some(proto::session_request::Request::Workspace(proto::WorkspaceRequest {
            base_rev: None,
            ask: Some(Ask::Get(ask::Get {})),
        })),
    }));
    match asked.answer.detail {
        Some(proto::answer::Detail::Workspace(held)) => held,
        _ => proto::WorkspaceSnapshot::default(),
    }
}

fn until_workspace(
    control: &mut zeno_harness::Control,
    what: &str,
    reached: impl Fn(&proto::WorkspaceSnapshot) -> bool,
) {
    until(what, || reached(&workspace(control)), String::new);
}

/// Changes the workspace as something other than the app does.
fn change_workspace(control: &mut zeno_harness::Control, ask: Ask) {
    let asked = control.ask(Service::Session(proto::SessionRequest {
        request: Some(proto::session_request::Request::Workspace(proto::WorkspaceRequest {
            base_rev: None,
            ask: Some(ask),
        })),
    }));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
}

fn set_frame(window: &str, x: f64, y: f64) -> ask::SetFrame {
    ask::SetFrame {
        window_id: window.to_string(),
        frame: Some(wire::Frame {
            x_points: x,
            y_points: y,
            width_points: 900.0,
            height_points: 600.0,
        }),
        full_screen: false,
        display_id: None,
    }
}

/// The tab a window has on screen, as `zeno window --json` says.
fn tab_on_screen(scratch: &Scratch, window: &str) -> Option<String> {
    let answer: Value =
        serde_json::from_str(&zeno(scratch, &["--window", window, "window", "--json"]))
            .expect("`zeno window --json` answers JSON");
    answer["tabs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|tab| tab["on_screen"].as_bool() == Some(true))
        .and_then(|tab| tab["tab"].as_str().map(str::to_string))
}

/// The tabs a window holds, by name, as `zeno window --json` lists them.
fn tabs_of(scratch: &Scratch, window: &str) -> Vec<String> {
    let answer: Value =
        serde_json::from_str(&zeno(scratch, &["--window", window, "window", "--json"]))
            .expect("`zeno window --json` answers JSON");
    answer["tabs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tab| tab["tab"].as_str().map(str::to_string))
        .collect()
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn a_second_launch_opens_its_window_in_the_running_app() {
    // A second launch of the same install and home - `open -n`, Finder, an older `zeno window
    // new` - hands what it was asked to do to the app already running, and exits without
    // becoming a second app (mip/0006-one-process.md, section 5; Fencil:
    // one-process-for-all-windows).
    let scratch = Scratch::new("second-launch");
    let daemon = holding_one_pane();
    scratch.point_at(&daemon);

    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_settled();
    let fresh = launch_again(&scratch, &["--fresh"]);
    app.until_windows_opened(2);
    // Asking for nothing in particular brings a window forward and opens none.
    let plain = launch_again(&scratch, &[]);
    app.until_settled();
    let records = app.stop();

    for (launch, outcome) in [("--fresh", &fresh), ("a plain launch", &plain)] {
        assert!(
            outcome.status.success()
                && String::from_utf8_lossy(&outcome.stderr).contains("handed to the Zeno"),
            "{launch} with the app running did not hand over and exit: {outcome:?}"
        );
    }
    expect_nothing_wrong(&records, &[]);
    let pids = values(&records, "window.opened", "pid");
    let windows = values(&records, "window.opened", "window");
    assert_eq!(pids.len(), 1, "a window opened in another process: {pids:?}");
    assert_eq!(windows.len(), 2, "the plain launch opened a window, or --fresh none: {windows:?}");
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn every_window_open_at_quit_comes_back() {
    // Quitting is not closing (mip/0006-one-process.md, section 4, kan a_2KAFWbZBa; Fencil:
    // quitting-is-not-closing): a quit ends
    // every window at once, so the next launch opens every one of them again.
    every_window_comes_back("quit-relaunch", Running::stop, &[]);
}

#[test]
#[ignore = "needs a logged-in GUI session: ./dev --contract"]
fn every_window_open_when_the_app_was_killed_comes_back() {
    // The same after `kill -9`, which writes nothing on the way out: a window is open in the
    // record from the moment it opens until somebody closes it.
    every_window_comes_back("kill-relaunch", Running::kill, &[]);
}

/// Opens a second window, ends the app with `ending`, launches it again, and checks both windows
/// came back.
fn every_window_comes_back(check: &str, ending: fn(Running) -> Vec<Value>, expected: &[&str]) {
    let scratch = Scratch::new(check);
    let daemon = holding_one_pane();
    scratch.point_at(&daemon);

    let mut app = Running::start(&built_app(), &scratch, &[], &[]);
    app.until_settled();
    zeno(&scratch, &["window", "new"]);
    app.until_windows_opened(2);
    app.until_settled();
    let before = ending(app);

    let mut again = Running::start(&built_app(), &scratch, &[], &[]);
    again.until_ready();
    again.until_windows_opened(2);
    // Settled before it is stopped, as the first launch was: stopped while its bridges were
    // still starting, they dial a window that has quit and say so in this run's log.
    again.until_settled();
    let after = again.stop();

    expect_nothing_wrong(&after, expected);
    let wanted = values(&before, "window.opened", "window");
    let back = values(&after, "window.opened", "window");
    assert_eq!(
        back, wanted,
        "the relaunch opened {back:?}, and the windows open when the app ended were {wanted:?}"
    );
}

/// Launches the app a second time in this check's home, as `open -n` would, and waits for it to
/// exit: a launch that is not the app has nothing to stay for.
fn launch_again(scratch: &Scratch, arguments: &[&str]) -> std::process::Output {
    let app = built_app();
    expect_on_the_internal_disk(&app);
    let mut command = Command::new(app);
    command.args(arguments).env_clear();
    for inherited in ["PATH", "USER", "LOGNAME", "SHELL", "TMPDIR"] {
        if let Some(value) = std::env::var_os(inherited) {
            command.env(inherited, value);
        }
    }
    let mut launched = command
        .env("HOME", scratch.home())
        .env("ZENO_LOG_FILE", scratch.root.join("second-launch.log"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("could not launch the app again: {error}"));
    let deadline = Instant::now() + Duration::from_secs(15);
    while launched.try_wait().ok().flatten().is_none() {
        if Instant::now() > deadline {
            let _ = launched.kill();
            panic!("a second launch with the app running did not exit: it became a second app");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    launched.wait_with_output().expect("the second launch's output can be read")
}

/// Runs the `zeno` the app put on every pane's PATH, against this check's home, and returns what
/// it printed.
fn zeno(scratch: &Scratch, arguments: &[&str]) -> String {
    let command = scratch.zeno_home().join("bin/zeno");
    let output = Command::new(&command)
        .args(arguments)
        .env_clear()
        .env("HOME", scratch.home())
        .env("ZENO_HOME", scratch.zeno_home())
        .output()
        .unwrap_or_else(|error| panic!("could not run {}: {error}", command.display()));
    assert!(
        output.status.success(),
        "`zeno {}` failed: {}",
        arguments.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn root() -> PathBuf {
    let Some(root) = std::env::var_os("ZENO_CONTRACT_ROOT").map(PathBuf::from) else {
        panic!(
            "ZENO_CONTRACT_ROOT is not set, so there is nowhere to keep this check's home.\n  \
             Impact: this check ran nothing.\n  Fix: run it through ./dev --contract, which \
             names a directory for this checkout."
        )
    };
    root
}

/// The app SwiftPM builds, which is what every check without a bundle launches.
fn built_app() -> PathBuf {
    handed("ZENO_CONTRACT_APP", "the app SwiftPM builds")
}

/// The same app inside `.build/zeno.app`, which is a different layout and not a cosmetic one:
/// the daemon moves into a helper bundle in Contents/Library.
fn bundled_app() -> PathBuf {
    handed("ZENO_CONTRACT_BUNDLE", "the app inside the assembled bundle")
}

/// Fails unless `app` is under this run's own directory. An app launched from a build directory on
/// an external drive makes macOS ask the person at this Mac, and hangs until they answer.
fn expect_on_the_internal_disk(app: &Path) {
    assert!(
        app.starts_with(root()),
        "{} is outside {}, so launching it could raise a permission prompt.\n  Fix: launch a copy, \
         as `./dev --contract` and `copy_of_the_bundle` make.",
        app.display(),
        root().display()
    );
}

fn handed(variable: &str, what: &str) -> PathBuf {
    let Some(path) = std::env::var_os(variable).map(PathBuf::from) else {
        panic!(
            "{variable} is not set, so there is no {what} to launch.\n  Impact: this check ran \
             nothing.\n  Fix: run it through ./dev --contract, which builds the app and the \
             bundle and says where they are."
        )
    };
    assert!(
        path.is_file(),
        "{variable} names {}, and nothing is there.\n  Impact: this check ran nothing.\n  Fix: \
         ./dev --contract builds it first; if it did, that step is what broke.",
        path.display()
    );
    path
}

/// A real daemon holding one tab of one pane, which is what a window has to have something to
/// show.
fn holding_one_pane() -> Daemon {
    let daemon = Daemon::start_built();
    make(&mut daemon.connect(), create(PANE, in_new_tab("t1")));
    daemon
}

/// A home of one check's own, and where its launch writes what it did.
///
/// HOME moves everything of Zeno's at once - its config, its arrangements, its daemon's
/// socket, the directory of commands it puts on every pane's PATH - so a check can neither read
/// the developer's settings nor leave a window's arrangement among them. Kept after the check
/// rather than removed with it, because the run log is what a failure is read from.
#[derive(Debug)]
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(check: &str) -> Scratch {
        let scratch = Scratch { root: root().join(check) };
        // Before the delete, not after, and that ordering was one of three daemon-leak faults
        // this tier once had (a_2I7ASgulK). Removing the directory takes the last run's socket
        // with it, and a daemon whose socket is gone cannot be reached to be asked to stop:
        // `./dev --doctor` reports it as unreachable and only a signal ends it. Every check ends
        // its own daemons; this is the recovery for a run interrupted before it could.
        scratch.end_daemons();
        let _ = std::fs::remove_dir_all(&scratch.root);
        std::fs::create_dir_all(scratch.zeno_home()).unwrap_or_else(|error| {
            panic!("could not make the check's home at {}: {error}", scratch.root.display())
        });
        scratch
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// Where the app keeps its own files under that home, found the way it finds them.
    fn zeno_home(&self) -> PathBuf {
        self.home().join(".zeno")
    }

    fn log(&self) -> PathBuf {
        self.root.join("run.jsonl")
    }

    fn write_config(&self, contents: &str) {
        let path = self.zeno_home().join("config.toml");
        std::fs::write(&path, contents)
            .unwrap_or_else(|error| panic!("could not write {}: {error}", path.display()));
    }

    /// Points the app at a daemon it did not start, the way a person would: by naming its
    /// socket in their own config file, where the app will find it.
    fn point_at(&self, daemon: &Daemon) {
        self.point_at_with(daemon, "");
    }

    /// [`Scratch::point_at`], with root keys of the config file set as `settings` has them.
    fn point_at_with(&self, daemon: &Daemon, settings: &str) {
        let named = daemon.zeno_config_with(&format!("{settings}\n{SHELL_CONFIG}"));
        let contents = std::fs::read_to_string(&named).expect("the harness wrote a config");
        self.write_config(&contents);
    }

    /// Stops every daemon an app started under this home, and names any still answering.
    fn end_daemons(&self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(self.zeno_home().join("daemon")) else {
            return Vec::new();
        };
        entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "sock"))
            .filter(|socket| {
                // A socket file outlives a daemon that was killed, so the stop failing says
                // nothing on its own; whether anything still answers is the test.
                let _ = launch::stop(socket, STOP_PATIENCE);
                answers(socket)
            })
            .collect()
    }
}

impl Drop for Scratch {
    /// A check that failed part way still ends the daemon its app started, so the leak a failure
    /// would otherwise leave is not a second thing for somebody to find.
    fn drop(&mut self) {
        self.end_daemons();
    }
}

/// Whether a daemon answers on `socket`.
fn answers(socket: &Path) -> bool {
    connection::connect(socket, ConnectionKind::Control, "zeno-contract").is_ok()
}

/// Fails if a daemon the app started is still running after being asked to stop.
///
/// Checked by every check that lets the app start one, rather than left to `./dev --doctor`,
/// because a leak that only shows up in a diagnostic somebody runs when already suspicious is a
/// leak nobody finds. Four runs of this tier once left eight strays before anything noticed
/// (a_2I7ASgulK).
fn expect_no_daemon_left(scratch: &Scratch) {
    let left = scratch.end_daemons();
    assert!(
        left.is_empty(),
        "the check left {} daemon(s) running: {left:?}. Each holds a pane and outlives the run, \
         and the next run deletes the directory its socket is in - after which it can only be \
         ended with a signal, so strays accumulate silently. Its log beside the socket says why \
         it would not stop.",
        left.len()
    );
}

/// The app, launched in a process group of its own, with the log it is writing.
#[derive(Debug)]
struct Running {
    app: Child,
    log: PathBuf,
}

impl Running {
    /// Launches `app` with `arguments`, in `scratch`'s home, with `environment` on top.
    ///
    /// The environment is built rather than inherited. This may itself run in a Zeno pane,
    /// whose `ZENO_PANE`, `ZENO_SOCKET` and `ZENO_HOME` would point the app under test at
    /// the developer's own window; and a GUI app is handed very little anyway. What is passed on
    /// is what launchd gives one - the user, the shell, the temporary directory - plus the PATH,
    /// which the bundle check replaces with launchd's own.
    fn start(
        app: &Path,
        scratch: &Scratch,
        environment: &[(&str, &str)],
        arguments: &[&str],
    ) -> Running {
        warm(app);
        Running::launch(app, scratch, environment, arguments)
    }

    /// The same, with nothing warmed first: for the check that the first launch is waited out.
    fn launch(
        app: &Path,
        scratch: &Scratch,
        environment: &[(&str, &str)],
        arguments: &[&str],
    ) -> Running {
        expect_on_the_internal_disk(app);
        let log = scratch.log();
        let _ = std::fs::remove_file(&log);
        let stderr = std::fs::File::create(scratch.root.join("stderr.log"))
            .expect("the check can write the app's stderr beside its log");
        let mut command = Command::new(app);
        command.args(arguments).env_clear();
        for inherited in ["PATH", "USER", "LOGNAME", "SHELL", "TMPDIR"] {
            if let Some(value) = std::env::var_os(inherited) {
                command.env(inherited, value);
            }
        }
        command
            .env("HOME", scratch.home())
            .env("ZENO_LOG_FILE", &log)
            // Or an agent that runs this tier is found above the app, and what the app asks for
            // the person is refused as that agent's.
            .env("ZENO_DAEMON_ENDS_WITH", std::process::id().to_string())
            .envs(environment.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .process_group(0);
        let app = command.spawn().unwrap_or_else(|error| {
            panic!("could not launch {}: {error}", app.display());
        });
        Running { app, log }
    }

    /// Waits until the app says it is ready, and fails if it says it could not be.
    fn until_ready(&mut self) {
        self.until_event("app.ready", "the app never finished launching");
    }

    /// Waits until the app has logged `event`, or has exited without it.
    fn until_event(&mut self, event: &str, why: &str) {
        let log = self.log.clone();
        let app = &mut self.app;
        until_within(
            &format!("the app to log {event}"),
            LAUNCH_PATIENCE,
            || {
                let records = read_log(&log);
                has(&records, event)
                    || has(&records, "app.setup.failed")
                    || app.try_wait().ok().flatten().is_some()
            },
            || events_seen(&read_log(&log)),
        );
        let records = read_log(&log);
        if let Some(failed) = of(&records, "app.setup.failed").next() {
            panic!("the app could not set itself up: {failed}");
        }
        expect_event(&records, event, why);
    }

    /// Waits for `app.ready`, and then until every pane the window was told to show has a bridge
    /// that attached and something painted - or until there is nothing left to wait for: the app
    /// came up with no pane to type into, or a bridge said it could not attach. Those are
    /// findings of their own, and each check names the one it is about.
    ///
    /// Fails once the app tells the person that a pane has no bridge.
    fn until_settled(&mut self) {
        self.until_ready();
        let log = self.log.clone();
        let app = &mut self.app;
        until_within(
            "every pane on screen to be typeable and painted",
            SETTLED_WITHIN,
            || {
                let records = read_log(&log);
                unsettled(&records).is_none()
                    || of(&records, "app.ready")
                        .any(|ready| field(ready, "typeable").as_deref() == Some("false"))
                    || has(&records, "bridge.attach.failed")
                    || pane_problem(&records).is_some()
                    || app.try_wait().ok().flatten().is_some()
            },
            || unsettled(&read_log(&log)).unwrap_or_else(|| "it settled as the wait ended".into()),
        );
        let records = read_log(&log);
        if let (Some(why), Some(problem)) = (unsettled(&records), pane_problem(&records)) {
            panic!("the app gave up on a pane: {problem}\n    {why}");
        }
    }

    /// Stops the app, and returns everything the run logged.
    fn stop(mut self) -> Vec<Value> {
        self.end();
        read_log(&self.log)
    }

    /// Kills the app outright, as a crash would, and returns everything the run logged.
    fn kill(mut self) -> Vec<Value> {
        let group = libc::pid_t::try_from(self.app.id()).expect("a pid fits a pid_t");
        // SAFETY: as in `end`: the group is this child's own and the child is unreaped.
        unsafe { libc::killpg(group, libc::SIGKILL) };
        let _ = self.app.wait();
        read_log(&self.log)
    }

    /// Waits until the app has opened `count` windows.
    fn until_windows_opened(&mut self, count: usize) {
        let log = self.log.clone();
        until_within(
            &format!("{count} windows to open"),
            LAUNCH_PATIENCE,
            || of(&read_log(&log), "window.opened").count() >= count,
            || events_seen(&read_log(&log)),
        );
    }

    /// Ends the app's whole process group: SIGTERM, then SIGKILL for an app still there.
    ///
    /// The group rather than the process, so nothing the app spawned into it outlives the check.
    /// A bridge is not among them - libghostty starts each in a session of its own, as a
    /// terminal's child - and goes when its pty does, which is when the app exits.
    fn end(&mut self) {
        if self.app.try_wait().ok().flatten().is_some() {
            return;
        }
        let group = libc::pid_t::try_from(self.app.id()).expect("a pid fits a pid_t");
        // SAFETY: killpg only sends a signal. The group is the one `process_group(0)` made for
        // this child, whose pid names it, and the child has not been reaped, so the id is not
        // one the system can have handed to anything else.
        unsafe { libc::killpg(group, libc::SIGTERM) };
        let deadline = Instant::now() + EXIT_PATIENCE;
        while Instant::now() < deadline {
            if self.app.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: as above; the child is still unreaped.
        unsafe { libc::killpg(group, libc::SIGKILL) };
        let _ = self.app.wait();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.end();
    }
}

/// Runs each helper the app will start, once, before the app does.
///
/// macOS holds the first exec of a binary it has not seen - which after a build is every one of
/// them - while it scans it: a freshly built zeno-daemon took 15.8 s to answer here, and 8 ms
/// the next time. The app waits a minute for the daemon it starts, which covers that, but the
/// typeable watch accuses a bridge after five seconds, so every check after a rebuild would be
/// judged on how long macOS took to scan rather than on what Zeno did. So each helper is run
/// first and asked for nothing it has to do: the exec is the point.
fn warm(app: &Path) {
    static WARMED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    if !WARMED.lock().unwrap_or_else(PoisonError::into_inner).insert(app.to_path_buf()) {
        return;
    }
    let beside = app.parent().expect("an executable is in a directory");
    let helpers = [
        (beside.join("zeno-daemon"), Some("--version")),
        // Which runs `zeno-daemon-main` as well.
        (beside.join("../Library/ZenoDaemon.app/Contents/MacOS/zeno-daemon"), Some("--version")),
        (beside.join("zeno-cli"), Some("--version")),
        // No arguments, which it answers with its usage.
        (beside.join("zeno-bridge"), None),
    ];
    for (helper, argument) in helpers {
        if helper.is_file() {
            let _ = Command::new(&helper)
                .args(argument)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// Every whole record the run has written so far.
///
/// Whole lines only: the app and its bridges are writing while this reads, so the last line may
/// be half there. Any finished line that does not parse fails the check, because the log is what
/// everything else here asserts on and has to survive concurrent writers.
fn read_log(path: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let finished = text.rfind('\n').map_or("", |end| &text[..end]);
    finished
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|error| {
                panic!("an unparseable log line in {}: {line:.120} ({error})", path.display())
            })
        })
        .collect()
}

fn event(record: &Value) -> &str {
    record["event"].as_str().unwrap_or_default()
}

/// A field as text. The shell writes every field as a string, the core some as numbers or
/// booleans, and a check reads them the same way either way.
fn field(record: &Value, name: &str) -> Option<String> {
    match &record[name] {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

fn of<'a>(records: &'a [Value], name: &str) -> impl DoubleEndedIterator<Item = &'a Value> {
    records.iter().filter(move |record| event(record) == name)
}

fn has(records: &[Value], name: &str) -> bool {
    of(records, name).next().is_some()
}

/// Every value `name` takes across the records of one event.
fn values(records: &[Value], event: &str, name: &str) -> BTreeSet<String> {
    of(records, event).filter_map(|record| field(record, name)).collect()
}

fn events_seen(records: &[Value]) -> String {
    let seen: BTreeSet<&str> = records.iter().map(event).collect();
    if seen.is_empty() {
        "the app logged nothing at all".to_string()
    } else {
        format!("the app logged: {}", seen.into_iter().collect::<Vec<_>>().join(", "))
    }
}

fn expect_event<'a>(records: &'a [Value], name: &str, why: &str) -> &'a Value {
    of(records, name)
        .next()
        .unwrap_or_else(|| panic!("no `{name}` record - {why}\n    {}", events_seen(records)))
}

/// Every warning and error the app raised, unless this check declared it.
///
/// Warnings count, and that is the point. Zeno's log lines carry their own impact - a
/// `pane.surface.deferred` says "this pane is blank until the core reaches its daemon" in the
/// record itself - so a run that raises one has already diagnosed a bug nobody has to think of
/// in advance. The blank-window bug of 2026-08-15 logged exactly that, at warn, while every
/// check here passed.
///
/// Declared rather than filtered by level, so that a check about a refusal says which refusal it
/// is about and a second unrelated one still fails the run.
fn expect_nothing_wrong(records: &[Value], expected: &[&str]) {
    let wrong: Vec<&Value> = records
        .iter()
        .filter(|record| matches!(record["level"].as_str(), Some("warn" | "error")))
        .filter(|record| {
            let name = event(record);
            !expected.contains(&name) && !UNGRANTABLE_NOTIFICATIONS.contains(&name)
        })
        .collect();
    let detail: Vec<String> = wrong.iter().take(5).map(ToString::to_string).collect();
    assert!(
        wrong.is_empty(),
        "{} record(s) the app itself called wrong:\n      {}{}\n    If one of these is expected \
         here, name it in this check's `expected`.",
        wrong.len(),
        detail.join("\n      "),
        if wrong.len() > 5 {
            format!("\n      ... and {} more", wrong.len() - 5)
        } else {
            String::new()
        }
    );
}

/// Every pane the window was told to show got a surface, a bridge that attached, and something
/// painted.
///
/// The gap this closes: `app.ready` with `typeable=true` is the core's answer to "is there a pane
/// the keyboard would go to", and it stays true while the window shows nothing at all. What a
/// person sees is a surface with bytes on it and a pane that answers the keyboard, and each of
/// those has its own records.
fn expect_every_pane_painted(records: &[Value]) {
    if let Some(why) = unsettled(records) {
        panic!("{why}");
    }
}

/// What is still missing before every pane on screen can be seen and typed into, if anything.
fn unsettled(records: &[Value]) -> Option<String> {
    let view: Vec<&Value> = of(records, "view.published").collect();
    if view.is_empty() {
        return Some(
            "the core never published a view, so the window was never told anything".into(),
        );
    }
    // Read out of the published tree, which is the only place the shell's own list of panes
    // appears in the log.
    let wanted: BTreeSet<String> = view
        .iter()
        .filter_map(|region| field(region, "tree"))
        .flat_map(|tree| panes_in(&tree))
        .collect();
    if wanted.is_empty() {
        return Some(format!(
            "the core published a view naming no panes at all, so the window is empty, and the \
             last thing it said it was showing was {:?}",
            view.last().and_then(|region| field(region, "tree"))
        ));
    }

    let surfaced = values(records, "surface.create", "pane");
    let missing: Vec<&String> = wanted.difference(&surfaced).collect();
    if !missing.is_empty() {
        return Some(format!(
            "the window was told to show {wanted:?} and built a surface for {surfaced:?}. \
             {missing:?} render as empty squares."
        ));
    }
    // The shell tells the core it acted on each bridge it was asked for, and the core times its
    // next ask from that (kan a_2YBZU4Ujx). A shell that stopped saying so would leave every
    // pane whose bridge never dials without anything asking for another.
    let reported = values(records, "bridge.started", "pane");
    let unreported: Vec<&String> = surfaced.difference(&reported).collect();
    if !unreported.is_empty() {
        return Some(format!(
            "{unreported:?} got a surface and the shell never told the core it started their \
             bridge, so a bridge of theirs that never dials is never asked for again"
        ));
    }
    // A surface that renders and swallows the keyboard is the failure that has cost this project
    // the most time, and it is invisible without asking per pane. `pane.typeable` is the moment
    // a bridge said it attached, which is the one that decides it.
    let typeable = values(records, "pane.typeable", "pane");
    let deaf: Vec<&String> = wanted.difference(&typeable).collect();
    if !deaf.is_empty() {
        return Some(format!(
            "{deaf:?} got a surface and no bridge said it attached, so those panes swallow every \
             keystroke while looking alive"
        ));
    }
    let painted = painted(records);
    let blank: Vec<&String> = wanted.difference(&painted).collect();
    if !blank.is_empty() {
        return Some(format!(
            "{blank:?} got a surface and never painted, so they are blank squares in a window \
             that believes it is showing them"
        ));
    }
    // A pane whose window closed and reopened has a second bridge, and all of the above was
    // already true of its first.
    let latest = |name: &str, pane: &str| {
        of(records, name)
            .filter(|record| pane_of(record).as_deref() == Some(pane))
            .filter_map(|record| record["mono_ns"].as_u64())
            .max()
    };
    let starting: Vec<&String> = wanted
        .iter()
        .filter(|pane| latest("bridge.painted", pane) < latest("bridge.started", pane))
        .collect();
    if !starting.is_empty() {
        return Some(format!(
            "{starting:?} got another bridge, and that one has not painted, so they show at most \
             what the one before it drew"
        ));
    }
    None
}

/// What the app told the person is wrong with a pane, if anything.
fn pane_problem(records: &[Value]) -> Option<String> {
    of(records, "problem.raised")
        .find(|problem| field(problem, "key").is_some_and(|key| key.starts_with("pane:")))
        .and_then(|problem| field(problem, "detail"))
}

/// The panes whose bridge wrote something to its surface.
///
/// A bridge names itself in `process` rather than repeating the pane on every record, and its
/// first write is reported at once rather than at the end of an interval.
fn painted(records: &[Value]) -> BTreeSet<String> {
    of(records, "bridge.painted").filter_map(pane_of).collect()
}

/// The pane a record is about: the one it names, or the one whose bridge wrote it.
fn pane_of(record: &Value) -> Option<String> {
    field(record, "pane")
        .or_else(|| record["process"].as_str()?.strip_prefix("bridge:").map(str::to_string))
}

/// The panes a published tree names: `columns(p1*, rows(p2*, p3*@0.5)@0.5)` names three.
///
/// A pane is its name followed by optional marks - `*` for a bound socket, a signed font offset -
/// and a split's ratio follows `@`, so a name is everything before the first of those.
fn panes_in(tree: &str) -> BTreeSet<String> {
    if tree.starts_with('(') {
        // `(not yet published)`, which names nothing.
        return BTreeSet::new();
    }
    tree.split(['(', ')', ',', ' '])
        .map(|token| token.split(['*', '+', '-', '@']).next().unwrap_or_default())
        .filter(|name| !name.is_empty() && *name != "columns" && *name != "rows")
        .map(str::to_string)
        .collect()
}

/// Every pane of a daemon's in its tree.
fn leaves(node: &proto::Node) -> BTreeSet<String> {
    match node.node.as_ref() {
        Some(proto::node::Node::Pane(name)) => BTreeSet::from([name.clone()]),
        Some(proto::node::Node::Split(split)) => {
            let mut panes = split.first.as_deref().map(leaves).unwrap_or_default();
            panes.extend(split.second.as_deref().map(leaves).unwrap_or_default());
            panes
        }
        Some(proto::node::Node::Foreign(_)) | None => BTreeSet::new(),
    }
}

/// Where the window heard the agent go, in order.
fn transitions(records: &[Value]) -> Vec<String> {
    of(records, "agent.state").filter_map(|record| field(record, "to")).collect()
}

/// The parent of process `pid`, as `ps` says it.
fn parent_of(pid: &str) -> String {
    let output = Command::new("ps").args(["-o", "ppid=", "-p", pid]).output().expect("ps runs");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}
