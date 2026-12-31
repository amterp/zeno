//! Whether the command somebody actually types drives a real window.
//!
//! The real binary, spawned as a process, against a real endpoint and a real daemon. Everything in
//! between has no other test: `argv.rs` proves a command line becomes the right request and
//! `zeno-seam/tests/seam/command.rs` proves the endpoint answers one, and neither of them would notice
//! that the binary cannot find the socket, renders nothing, or exits zero on a refusal. Each of
//! those failures looks the same from a pane: the CLI does nothing.
//!
//! The child's environment is cleared rather than inherited, and that is load-bearing rather than
//! tidy. This suite is developed inside Zeno, so an inherited `ZENO_SOCKET` would point the
//! test at the developer's own window - splitting real panes and typing into them.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use prost::Message;
use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;
use zeno::proto::{OpenWindow, Request, Response, Startup, request, response};
use zeno_harness::{Daemon, until, until_file, until_some};

#[test]
fn relative_cwd_for_a_named_pane_is_only_accepted_on_the_callers_machine() {
    use zeno_harness::requests::{create, in_new_tab, make, snapshot};

    let _turn = zeno::testing::fresh_session();
    let far = Daemon::start_built();
    std::os::unix::fs::symlink(
        conformance::repo_root().join("crates/zeno-daemon/tests/fixtures/ssh-link"),
        far.root().join("ssh"),
    )
    .unwrap();
    let path = format!("{}:/usr/bin:/bin", far.root().display());
    let ssh_log = far.root().join("ssh-calls");
    let near = Daemon::start_with(
        zeno_harness::built_daemon(),
        &[("PATH", &path), ("ZENO_TEST_SSH_LOG", ssh_log.to_str().unwrap())],
    );
    make(&mut near.connect(), create("on_laptop", in_new_tab("near_tab")));
    make(&mut far.connect(), create("on_ssh", in_new_tab("far_tab")));
    let config = near.root().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[[daemon]]\nid = 'local'\nsocket = {:?}\n\
             [[daemon]]\nid = 'devenv'\nhost = 'devenv'\nsocket = {:?}\n",
            near.socket_path(),
            far.socket_path(),
        ),
    )
    .unwrap();
    let mut here = canvas_window(&near, &config);
    here[1].1 = "on_laptop".to_string();
    let local_pane = &here[1].1;
    let mut there = here.clone();
    there[1].1 = "on_ssh".to_string();
    until_some("the window to find the SSH pane", || {
        let window = json_from(&run(&["window", "--json"], &here));
        window["panes"].as_array()?.iter().any(|pane| pane["pane"] == "on_ssh").then_some(())
    });

    for (environment, pane) in [(&here, "on_ssh"), (&there, local_pane.as_str())] {
        let refused = run(&["pane", "new", "--pane", pane, "--cwd", "."], environment);
        assert_eq!(refused.code, 1, "target {pane}: {}{}", refused.out, refused.errors);
        assert!(refused.errors.contains("absolute path"), "{}", refused.errors);
    }
    let helper = run(&["pane", "new", "--helper-of", "on_ssh", "--cwd", "."], &here);
    assert_eq!(helper.code, 1, "{}{}", helper.out, helper.errors);
    assert!(helper.errors.contains("absolute path"), "{}", helper.errors);
    let focused = run(&["focus", "on_ssh"], &here);
    assert_eq!(focused.code, 0, "{}", focused.errors);
    let implicit = run(&["pane", "new", "--cwd", "."], &here[..1]);
    assert_eq!(implicit.code, 1, "{}{}", implicit.out, implicit.errors);
    assert!(implicit.errors.contains("absolute path"), "{}", implicit.errors);
    assert_eq!(snapshot(&mut near.connect()).panes.len(), 1);
    assert_eq!(snapshot(&mut far.connect()).panes.len(), 1);

    let directory = std::env::current_dir().unwrap();
    let absolute = directory.to_str().unwrap();
    for (environment, pane, cwd, daemon) in [
        (&here, local_pane.as_str(), ".", &near),
        (&there, "on_ssh", ".", &far),
        (&here, "on_ssh", absolute, &far),
    ] {
        let made = run(&["pane", "new", "--pane", pane, "--cwd", cwd, "--json"], environment);
        assert_eq!(made.code, 0, "{}", made.errors);
        let pane = json_from(&made);
        let panes = snapshot(&mut daemon.connect()).panes;
        let created = panes.iter().find(|held| held.pane == pane["pane"]).unwrap();
        assert_eq!(Path::new(&created.directory), directory);
    }
}

#[test]
fn zoom_flags_resolve_panes_and_report_the_active_set() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let environment = canvas_window(&daemon, &daemon.zeno_config());
    let first = &environment[1].1;
    let split = |side: &str| {
        let made = run(&["pane", "new", "--pane", first, side, "--json"], &environment);
        assert_eq!(made.code, 0, "{}", made.errors);
        json_from(&made)["pane"].as_str().unwrap().to_string()
    };
    let second = split("--down");
    let third = split("--right");
    let zoom = |args: &[&str]| {
        let called = run(args, &environment);
        assert_eq!(called.code, 0, "{}", called.errors);
        let window = json_from(&run(&["window", "--json"], &environment));
        window["tabs"][0].clone()
    };
    let named = run(&["pane", "rename", "--pane", &second, "add"], &environment);
    assert_eq!(named.code, 0, "{}", named.errors);
    let tab = zoom(&["zoom", "add", &third]);
    assert_eq!(tab["zoomed_pane_ids"], json!([second, third]));
    assert_eq!(tab["zoomed_count"], 2);
    assert_eq!(tab["tab_tile_count"], 3);
    assert!(tab["layout"].to_string().contains(first));

    let tab = zoom(&["zoom", "--remove", &second]);
    assert_eq!(tab["zoomed"], third);
    let tab = zoom(&["zoom", "--add", first]);
    assert_eq!(tab["zoomed_pane_ids"], json!([third, first]));
    assert_eq!(zoom(&["zoom", "--off"])["zoomed_count"], 0);
    assert_eq!(zoom(&["zoom", "add"])["zoomed"], second);
}

#[test]
fn a_canvas_round_trips_text_and_image_bytes_through_the_cli() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let environment =
        canvas_window(&daemon, &daemon.zeno_config_with("canvas_policy = \"offline\""));
    let terminal = &environment[1].1;
    let missing = run_reading(&["canvas", "write"], &environment, b"Missing");
    assert_eq!(missing.code, 1, "{}", missing.errors);
    assert!(missing.errors.contains("no open canvas"), "{}", missing.errors);

    let source = daemon.root().join("example.HTML");
    let original = b"<p>Text</p>\n\x1b[31mred\x1b[0m  \n\n";
    std::fs::write(&source, original).unwrap();
    let opened = run(&["canvas", "open", source.to_str().unwrap(), "--title", "One"], &environment);
    assert_eq!(opened.code, 0, "{}", opened.errors);
    assert!(!opened.errors.contains("from the network"), "{}", opened.errors);
    let name = opened.out.trim();
    // A canvas has no agent state to change, so a wait on one would never end.
    let waited =
        run(&["pane", "wait", "--pane", name, "--until", "idle", "--timeout", "5"], &environment);
    assert_eq!(waited.code, 1, "{}", waited.errors);
    assert!(waited.errors.contains(&format!("pane {name} is a canvas")), "{}", waited.errors);
    let read = run_process(&["canvas", "read", "--pane", name], &environment, b"");
    assert!(read.status.success(), "{read:?}");
    assert_eq!(read.stdout, original);
    let output = daemon.root().join("export.html");
    let exported = run(
        &["canvas", "read", "--pane", name, "--output", output.to_str().unwrap()],
        &environment,
    );
    assert_eq!(exported.code, 0, "{}", exported.errors);
    assert!(exported.out.is_empty());
    assert_eq!(std::fs::read(output).unwrap(), original);
    assert_eq!(
        json_from(&run(&["canvas", "read", "--json"], &environment)),
        // No window has drawn the page, so nothing is known of its scripts.
        json!({ "kind": "html", "title": "One", "revision": 1, "script_errors": null }),
    );

    let image = include_bytes!("../../../zeno-daemon/tests/fixtures/canvas/pixel.png");
    let written = run_reading(&["canvas", "write", "--kind", "image"], &environment, image);
    assert_eq!(written.code, 0, "{}", written.errors);
    assert_eq!(written.out.trim(), "2");
    let read = run_process(&["canvas", "read"], &environment, b"");
    assert!(read.status.success(), "{read:?}");
    assert_eq!(read.stdout, image);

    // This window keeps its canvases off the network, so a page linking a CDN is written with a
    // note that says which setting blocks it.
    let linked = br#"<script src="https://cdn.example/chart.js"></script><canvas></canvas>"#;
    let written = run_reading(&["canvas", "write", "--kind", "html"], &environment, linked);
    assert_eq!(written.code, 0, "{}", written.errors);
    assert_eq!(written.out.trim(), "3");
    assert!(
        written.errors.contains(
            "zeno: this page loads https://cdn.example/chart.js from the network, which \
             `canvas_policy = \"offline\"` blocks"
        ),
        "{}",
        written.errors
    );

    let second =
        run_reading(&["canvas", "open", "--tab", "--title", "In a tab"], &environment, b"# Second");
    assert_eq!(second.code, 0, "{}", second.errors);
    let window = json_from(&run(&["window", "--json"], &environment));
    assert_eq!(window["keyboard"], json!(terminal));
    let canvas = window["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["callsign"] == second.out.trim())
        .unwrap();
    assert_eq!((&canvas["type"], &canvas["content"]), (&"canvas".into(), &"web".into()));
    assert_eq!(canvas["state"], "unknown");
    assert_eq!(canvas["canvas"], json!({ "kind": "markdown", "title": "In a tab", "revision": 1 }));
    let readable = run(&["window"], &environment);
    assert!(readable.out.lines().any(|line| line.contains("canvas") && line.contains("In a tab")));
    let ambiguous = run_reading(&["canvas", "write"], &environment, b"Too many");
    assert_eq!(ambiguous.code, 1, "{}", ambiguous.errors);
    assert!(
        ambiguous.errors.contains(name) && ambiguous.errors.contains(second.out.trim()),
        "{}",
        ambiguous.errors
    );
}

#[test]
fn a_canvas_write_with_unknown_durability_exits_four() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_with(
        zeno_harness::built_daemon(),
        &[("ZENO_DAEMON_CANVAS_FAULT", "fail-after-rename")],
    );
    let environment = canvas_window(&daemon, &daemon.zeno_config());
    let opened = run_reading(&["canvas", "open"], &environment, b"Original");
    assert_eq!(opened.code, 0, "{}", opened.errors);
    let refused = run_reading(&["canvas", "write"], &environment, b"Replacement");
    assert_eq!(refused.code, 4, "{}", refused.errors);
    assert!(refused.errors.contains("The durability of this write is unknown."));
    let current = run(&["canvas", "read"], &environment);
    assert_eq!(current.code, 0, "{}", current.errors);
    assert_eq!(current.out, "Replacement");
    assert_eq!(json_from(&run(&["canvas", "read", "--json"], &environment))["revision"], 2,);
}

fn canvas_window(daemon: &Daemon, config: &Path) -> Vec<(&'static str, String)> {
    let socket = daemon.root().join("command.sock").to_string_lossy().into_owned();
    accepted(&dispatch(request::Payload::Startup(Startup {
        config_path: config.to_string_lossy().into_owned(),
        command_socket_path: socket.clone(),
        ..Startup::default()
    })));
    accepted(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    let mut environment = vec![("ZENO_SOCKET", socket)];
    let terminal = until_some("the window to show a terminal pane", || {
        let window = json_from(&run(&["window", "--json"], &environment));
        window["keyboard"].as_str().map(str::to_string)
    });
    environment.push(("ZENO_PANE", terminal));
    environment
}

#[test]
fn window_shows_program_status_and_pane_wait_follows_it_with_no_agent() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let attached = canvas_window(&daemon, &daemon.zeno_config());
    let pane = &attached[1].1;
    daemon.type_into(pane, r"printf '\033]7501;state=done:id=build:msg=QnVpbGQgY29tcGxldGU=\007'");
    let status = |environment: &[(&str, String)]| {
        until_some("the window to list the program's result", || {
            let shown = json_from(&run(&["window", "--json"], environment));
            let row = shown["panes"].as_array()?.iter().find(|row| row["pane"] == *pane)?;
            (row["display_state"] == "done").then(|| row.clone())
        })
    };
    let detached = [
        ("ZENO_SOCKET", daemon.root().join("absent.sock").to_string_lossy().into_owned()),
        ("ZENO_DAEMON_SOCKET", daemon.socket_path().to_string_lossy().into_owned()),
        ("ZENO_HOME", daemon.root().join("absent-window-home").to_string_lossy().into_owned()),
    ];
    for environment in [attached.as_slice(), &detached] {
        let row = status(environment);
        assert_eq!(row["state"], "unknown", "{row}");
        assert_eq!(row["display_state_source"], "osc7501", "{row}");
        assert_eq!(row["program_status"][0]["message"], "Build complete", "{row}");
        assert!(run(&["window"], environment).out.contains("Build complete"));
        // With no agent in the pane, the program's own report is the only state it has, so a
        // wait follows it: its `done` counts as idle.
        let wait = run(
            &["pane", "wait", "--pane", pane, "--until", "idle", "--timeout", "5"],
            environment,
        );
        assert_eq!(wait.code, 0, "wait did not follow the program: {}\n{}", wait.out, wait.errors);
    }
}

#[test]
fn a_pane_can_drive_the_window_it_is_drawn_in() {
    let _turn = zeno::testing::fresh_session();
    // An empty daemon: a window opening onto nothing asks its daemon for a first tab, and that
    // tab's pane is the one this test stands in.
    let daemon = Daemon::start_built();

    // Inside the daemon's own scratch directory, so the run leaves nothing behind and two runs of
    // this test in parallel cannot collide on one path.
    let socket = daemon.root().join("command.sock");
    let socket = socket.to_string_lossy().into_owned();
    accepted(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        command_socket_path: socket.clone(),
        ..Startup::default()
    })));
    accepted(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));

    // What a pane Zeno made is handed. From here on this test is exactly what a program inside
    // that pane can do, and nothing else.
    let inside =
        |pane: &str| vec![("ZENO_SOCKET", socket.clone()), ("ZENO_PANE", pane.to_string())];

    let first = until_some("the window to describe the pane the daemon holds", || {
        let window = json_from(&run(&["window", "--json"], &inside("")));
        let pane = window["panes"].get(0)?.clone();
        Some(pane["pane"].as_str()?.to_string())
    });
    assert!(
        first.starts_with('p'),
        "the CLI is answered with Zeno's own name for a pane, which is unique across every \
         machine the window shows and is what every other command addresses. Got {first:?}"
    );

    // The gesture the cards are about: an agent in a pane makes another pane below itself, names
    // it, and is told what it is called - naming no pane, because it is standing in one.
    let made = run(&["pane", "new", "--down", "--name", "🤖 A"], &inside(&first));
    assert_eq!(made.code, 0, "`zeno pane new` failed: {}", made.errors);
    let called = made.out.trim().to_string();
    let made_pane = until_some("the window to list the new pane `pane new` named", || {
        let window = json_from(&run(&["window", "--json"], &inside(&first)));
        id_of(&window, &called).filter(|made| *made != first)
    });

    let window =
        until_some("the window to list the pane under the name the split asked for", || {
            let window = json_from(&run(&["window", "--json"], &inside(&first)));
            let named = window["panes"]
                .as_array()?
                .iter()
                .any(|pane| pane["pane"] == json!(made_pane) && pane["name"] == json!("🤖 A"));
            named.then_some(window)
        });

    // The keyboard stayed where it was, asked of the CLI's own answer rather than of the core:
    // what a script means by making a pane is `leave my cursor alone`, and the flag that says
    // otherwise defaults to off.
    assert_eq!(
        window["keyboard"],
        json!(first),
        "a split that did not ask for focus took it anyway: {window}"
    );

    let tab = a_tab_is_addressable_by_name(&window, &inside(&first));

    // The other rendering of the same answer. Read here rather than eyeballed because it is what a
    // person sees, and because a pane whose name lines up in a column is the whole reason the
    // column widths are computed at all.
    let readable = run(&["window"], &inside(&first));
    assert_eq!(readable.code, 0, "`zeno window` failed: {}", readable.errors);
    let (first_called, made_called) = (callsign(&window, &first), callsign(&window, &made_pane));
    for expected in [&first_called, &made_called, &tab, "🤖 A", "local", "tab 1"] {
        assert!(
            readable.out.contains(expected),
            "`zeno window` said nothing about {expected:?}, so somebody reading it cannot see \
             what the window holds:\n{}",
            readable.out
        );
    }
    // The keyboard, marked in the gutter of its own row rather than anywhere else on the page - so
    // this is asserted on the line and not on the output, which is the whole difference between
    // saying which pane has it and merely mentioning that some pane does.
    let has_keyboard: Vec<&str> =
        readable.out.lines().filter(|line| line.trim_start().starts_with('▸')).collect();
    assert_eq!(
        has_keyboard.len(),
        1,
        "exactly one pane has the window's keyboard, and {} rows are marked as having it:\n{}",
        has_keyboard.len(),
        readable.out
    );
    assert!(
        has_keyboard[0].contains(&first_called),
        "the keyboard is marked on the wrong row - it is on {first_called}, and the marked row is \
         {:?}",
        has_keyboard[0]
    );
    assert!(
        !readable.out.contains('\u{1b}'),
        "`zeno window` wrote colour escapes into a pipe. Anything reading this output has to \
         strip them, and a pane name with one in the middle is not the name:\n{:?}",
        readable.out
    );

    // Text to a pane by name, which is an agent instructing another. Read off the filesystem
    // rather than the pane's screen: a grid wraps at its width and carries the shell's own echo of
    // the command, so reading one cannot tell `it ran` from `it is sitting at the prompt`.
    let told = daemon.root().join("told.txt");
    let sending = format!("printf 'told' > {}", told.display());
    let sent = run(&["pane", "send", "--pane", &made_pane, &sending, "--enter"], &inside(&first));
    assert_eq!(sent.code, 0, "`zeno pane send` failed: {}", sent.errors);
    until_file(&told, "text sent to a pane by name to have run there");
    text_can_come_from_a_file_or_stdin(daemon.root(), &made_pane, &inside(&first));

    a_pane_can_be_read_back(&made_pane, &inside(&first));
    every_pane_says_since_when(&inside(&first));
    what_an_agent_says_and_a_bell_are_in_the_window(&daemon, &made_pane, &inside(&first));
    the_tab_on_screen_is_described(&inside(&first));
    the_arrangement_is_readable(&first, &made_pane, &inside(&first));
    the_layout_is_drawn_and_sized(&first, &made_pane, &inside(&first));
    an_uneven_tab_is_evened_out(&first, &made_pane, &inside(&first));
    the_machines_are_named_well_enough_to_end_one(&inside(&first));
    // While both panes are still in one tab and on screen, which is what stepping walks.
    the_keyboard_steps_without_being_given_a_name(&first, &made_pane, &inside(&first));

    let (tabbed_pane, second_tab) = a_tab_is_made_and_equipped(&daemon, &inside(&first));
    a_pane_moves_to_another_tab(&made_pane, &tabbed_pane, &second_tab, &inside(&first));

    only_making_a_pane_prints_a_pane(&made_pane, &tab, &inside(&first));
    a_tab_nobody_holds_is_refused_by_name(&inside(&first));
    a_mistyped_flag_is_refused_and_says_what_was_meant(&inside(&first));
    an_agent_makes_helpers_that_are_listed_as_its_own(&first, &inside(&first));
    a_pane_is_hidden_quiet_and_brought_back(daemon.root(), &tab, &inside(&first));
    with_no_window_to_ask_nothing_is_guessed(daemon.root());
}

/// An agent starting agents for its own work: helpers made from inside its pane go into one
/// hidden tab, quiet unless `--notify`, and every row in `--json` says whose they are.
fn an_agent_makes_helpers_that_are_listed_as_its_own(parent: &str, environment: &[(&str, String)]) {
    let helpers: Vec<String> = [&["--helper"][..], &["--helper", "--notify"]]
        .iter()
        .map(|flags| {
            let made = run(&[&["pane", "new"][..], flags].concat(), environment);
            assert_eq!(made.code, 0, "`zeno pane new {flags:?}` failed: {}", made.errors);
            made.out.trim().to_string()
        })
        .collect();
    // The panes of the hidden tab holding the first helper, by callsign as `pane new` printed
    // them, each with whose helper it is and whether it is quiet.
    let shared_tab = |window: &Value| -> Option<Vec<(String, Value, Value)>> {
        let tabs = window["hidden"].as_array()?;
        let panes = tabs
            .iter()
            .filter_map(|tab| tab["panes"].as_array())
            .find(|panes| panes.iter().any(|pane| pane["callsign"] == json!(helpers[0])))?;
        let named = |pane: &Value| pane["callsign"].as_str().unwrap_or_default().to_string();
        Some(
            panes
                .iter()
                .map(|pane| (named(pane), pane["parent"].clone(), pane["quiet"].clone()))
                .collect(),
        )
    };
    let (window, shared) = until_some("both helpers to be listed hidden, in one tab", || {
        let window = json_from(&run(&["window", "--json"], environment));
        let shared = shared_tab(&window).filter(|shared| shared.len() == 2)?;
        Some((window, shared))
    });
    for (pane, made_by, quiet) in &shared {
        assert_eq!(made_by, &json!(parent), "{pane} is listed as somebody else's helper: {window}");
        let notifies = *pane == helpers[1];
        assert_eq!(quiet, &json!(!notifies), "{pane} quiet unless --notify: {window}");
    }
    let row = window["panes"].as_array().unwrap().iter().find(|pane| pane["pane"] == json!(parent));
    assert_eq!(row.map(|row| &row["parent"]), Some(&Value::Null), "the agent is nobody's helper");

    // Read as a person reads it, both are listed under the agent, a level in, and not under
    // `hidden`, which they leave.
    let readable = run(&["window"], environment);
    assert_eq!(readable.code, 0, "`zeno window` failed: {}", readable.errors);
    let readable = readable.out;
    let rows: Vec<&str> = readable.lines().collect();
    let parent_called = callsign(&window, parent);
    let parent_row =
        rows.iter().position(|row| row.contains(&parent_called)).expect("the agent is listed");
    assert!(rows[parent_row].contains("2 helpers"), "{readable}");
    for row in &rows[parent_row + 1..parent_row + 3] {
        assert!(row.contains("(hidden"), "a helper is not listed under its parent:\n{readable}");
    }
    assert!(!rows.contains(&"hidden"), "the helpers are listed under `hidden` too:\n{readable}");

    for helper in &helpers {
        let closed = run(&["pane", "close", "--pane", helper], environment);
        assert_eq!(closed.code, 0, "closing a helper failed: {}", closed.errors);
    }
}

/// The headless agent: a pane made hidden and quiet, which no window shows and which is still
/// typed into and read by name, then brought back, let notify again, and closed.
fn a_pane_is_hidden_quiet_and_brought_back(
    root: &Path,
    visible_tab: &str,
    environment: &[(&str, String)],
) {
    let made = run(&["--json", "pane", "new", "--hidden", "--quiet"], environment);
    assert_eq!(made.code, 0, "`zeno pane new --hidden` failed: {}", made.errors);
    let said = json_from(&made);
    let hidden = said["pane"].as_str().unwrap_or_else(|| panic!("no pane: {said}")).to_string();
    let drawn =
        said["callsign"].as_str().unwrap_or_else(|| panic!("no callsign: {said}")).to_string();
    // A visible tab's label is printed before the hidden pane's row.
    let label = format!("watching {drawn}");
    let renamed = run(&["tab", "rename", "--tab", visible_tab, &label], environment);
    assert_eq!(renamed.code, 0, "`zeno tab rename` failed: {}", renamed.errors);
    let listed = |window: &Value| -> Option<Value> {
        window["hidden"]
            .as_array()?
            .iter()
            .flat_map(|tab| tab["panes"].as_array().into_iter().flatten())
            .find(|pane| pane["pane"] == json!(hidden))
            .cloned()
    };
    let window = until_some("the window to list the tab label and the hidden, quiet pane", || {
        let window = json_from(&run(&["window", "--json"], environment));
        let named = window["tabs"]
            .as_array()?
            .iter()
            .any(|tab| tab["tab"] == visible_tab && tab["given_name"] == label);
        (named && listed(&window)?["quiet"] == json!(true)).then_some(window)
    });
    let row = window["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pane| pane["pane"] == json!(hidden))
        .unwrap_or_else(|| panic!("`panes` leaves out a hidden pane: {window}"));
    assert_eq!(
        (&row["layout"], &row["window"], &row["place"]),
        (&json!("hidden"), &Value::Null, &json!(0)),
        "a hidden pane is listed as one of the window's own: {window}"
    );
    let readable = run(&["window"], environment);
    assert_eq!(readable.code, 0, "`zeno window` failed: {}", readable.errors);
    let callsign = listed(&window).and_then(|pane| pane["callsign"].as_str().map(str::to_string));
    let callsign = callsign.expect("a hidden pane has a callsign");
    assert_eq!(callsign, drawn, "`pane new` said another callsign than the window lists");
    let row = readable
        .out
        .lines()
        .skip_while(|line| *line != "hidden")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .find(|line| line.split_whitespace().next() == Some(callsign.as_str()))
        .unwrap_or_default();
    assert!(
        row.contains("(quiet)"),
        "`zeno window` does not list the pane under `hidden`, saying it is quiet:\n{}",
        readable.out
    );
    assert!(!row.contains("(off screen)"), "a hidden pane is not off screen, it is hidden: {row}");

    // Typed into by name, though nothing shows it, as an agent instructing a sub-agent does.
    let ran = root.join("hidden-ran.txt");
    let sending = format!("printf 'ran' > {}", ran.display());
    let sent = run(&["pane", "send", "--pane", &hidden, &sending, "--enter"], environment);
    assert_eq!(sent.code, 0, "sending to a hidden pane failed: {}", sent.errors);
    until_file(&ran, "text sent to a hidden pane to have run there");

    let shown = run(&["pane", "show", "--pane", &hidden], environment);
    assert_eq!(shown.code, 0, "`zeno pane show` failed: {}", shown.errors);
    let quieted = run(&["pane", "quiet", "--pane", &hidden, "--off"], environment);
    assert_eq!(quieted.code, 0, "`zeno pane quiet --off` failed: {}", quieted.errors);
    until_some("the pane to be back in the window and to notify again", || {
        let window = json_from(&run(&["window", "--json"], environment));
        let pane = window["panes"].as_array()?.iter().find(|pane| pane["pane"] == json!(hidden))?;
        (pane["quiet"] == json!(false) && listed(&window).is_none()).then_some(())
    });

    let hid = run(&["pane", "hide", "--pane", &hidden], environment);
    assert_eq!(hid.code, 0, "`zeno pane hide` failed: {}", hid.errors);
    until_some("the pane to be hidden again", || {
        listed(&json_from(&run(&["window", "--json"], environment)))
    });
    let closed = run(&["pane", "close", "--pane", &hidden], environment);
    assert_eq!(closed.code, 0, "closing a hidden pane by name failed: {}", closed.errors);
    until_some("the hidden pane to close", || {
        listed(&json_from(&run(&["window", "--json"], environment))).is_none().then_some(())
    });
}

/// A send whose text never went through a shell's quoting (kan a_2M9T8iOgk).
///
/// Each line carries a single quote, which is exactly what could not be passed through two
/// shells as an argument, and ends in the newline a file or a heredoc ends in. What becomes of
/// that newline is pinned in `cli.json`; this is the text arriving at all. Read off the
/// filesystem for the reason the positional send above is.
fn text_can_come_from_a_file_or_stdin(root: &Path, pane: &str, environment: &[(&str, String)]) {
    let filed = root.join("filed.txt");
    let brief = root.join("brief.sh");
    std::fs::write(&brief, format!("printf 'it'\"'\"'s filed' > {}\n", filed.display()))
        .expect("the daemon's scratch root is writable");
    let sent = run(
        &["pane", "send", "--pane", pane, "--file", &brief.to_string_lossy(), "--enter"],
        environment,
    );
    assert_eq!(sent.code, 0, "`zeno pane send --file` failed: {}", sent.errors);
    until_file(&filed, "text sent from a file to have run in the pane");

    let piped = root.join("piped.txt");
    let sent = run_reading(
        &["pane", "send", "--pane", pane, "-", "--enter"],
        environment,
        format!("printf 'it'\"'\"'s piped' > {}\n", piped.display()).as_bytes(),
    );
    assert_eq!(sent.code, 0, "`zeno pane send -` failed: {}", sent.errors);
    until_file(&piped, "text sent on stdin to have run in the pane");
}

/// Every machine the window is attached to, and enough about it to end one on purpose.
///
/// The census `a_28YghIUw2` asked for. A daemon's process says nothing about the work inside
/// it, so pairing the two is Zeno's to keep - and without it, twenty daemons on a machine are
/// twenty identical rows and the one holding somebody's live agent is picked by age, which picks
/// wrong.
fn the_machines_are_named_well_enough_to_end_one(environment: &[(&str, String)]) {
    let window = json_from(&run(&["window", "--json"], environment));
    let machines = window["daemons"].as_array().expect("a window names its machines");
    assert_eq!(machines.len(), 1, "this window is attached to one daemon: {machines:?}");
    let machine = &machines[0];

    // The socket, because it is the one thing that names *this* daemon and not the one beside
    // it, and so the one thing a by-hand stop can be pointed at.
    assert!(
        machine["socket"].as_str().is_some_and(|socket| socket.contains(".sock")),
        "a machine with no socket cannot be ended deliberately: {machine}"
    );
    // Started or adopted, which is the distinction nothing recorded. This daemon was already
    // running when the window opened, because the test started it.
    assert_eq!(machine["started_by_zeno"], json!(false));
    assert_eq!(machine["host"], json!(""), "this daemon is on this machine");
    // The color its swatch in the agent list is painted, so a script can match what a person
    // sees. No `[[daemon]]` block names one here, so it is the color drawn from its name.
    assert!(
        machine["color"].as_str().is_some_and(|color| {
            color.len() == 7
                && color.starts_with('#')
                && color[1..].chars().all(|digit| digit.is_ascii_hexdigit())
        }),
        "a machine says the color of its swatch: {machine}"
    );
    assert!(
        machine["panes"].as_u64().is_some_and(|panes| panes > 0),
        "a machine holding panes should say how many: {machine}"
    );
    // And where they are, because a count is a number people agree to and a directory is a
    // thing they recognise.
    assert!(
        machine["directories"].as_array().is_some_and(|held| !held.is_empty()),
        "a machine holding panes should say where they are: {machine}"
    );
}

/// A tab name that resolves to nothing is refused, and the refusal says which name.
///
/// The daemon is not on the command line - a tab name is unique across machines, so the window
/// finds which one holds it. That is what makes this the case worth having: the lookup either finds
/// the tab or finds nothing, and "nothing" used to be unreachable because a request with no daemon
/// was refused before the tab was ever looked for.
fn a_tab_nobody_holds_is_refused_by_name(environment: &[(&str, String)]) {
    let refused = run(&["tab", "focus", "t000000000"], environment);
    assert_eq!(
        refused.code, 1,
        "a tab the window does not hold should be refused by the window and exit 1, and exited \
         {}. stderr:\n{}",
        refused.code, refused.errors
    );
    assert!(
        refused.errors.contains("t000000000"),
        "the refusal does not name the tab that went nowhere, so whoever sent it cannot tell \
         which of several names was stale:\n{}",
        refused.errors
    );
}

/// A tab can be found by name and acted on by name.
///
/// The half of this surface a script could read and not act on until tabs were named: `zeno
/// window` described every tab and gave no id, so the only way to reach one was to focus a pane in
/// it - which means already knowing a pane in it.
///
/// Both halves of the read are asserted because either alone is useless: a name in `tabs[]` nothing
/// can join to, or a pane pointing at a tab the answer does not describe. Then the rename, named
/// outright rather than left to the keyboard, because a script's own tab is not the one the
/// keyboard is in. No daemon travels with any of it.
fn a_tab_is_addressable_by_name(window: &Value, environment: &[(&str, String)]) -> String {
    let tab = window["tabs"][0]["tab"].as_str().unwrap_or_default().to_string();
    assert!(
        tab.starts_with('t'),
        "the CLI is answered with Zeno's own name for a tab, which is unique across every \
         machine the window shows and is what `zeno tab` addresses. Got {tab:?} from {window}"
    );
    assert_eq!(
        window["panes"][0]["tab"],
        json!(tab),
        "a pane says which tab holds it by name, which is the only way a pane can find its own \
         tab - nothing in its environment says: {window}"
    );

    let renamed = run(&["tab", "rename", "--tab", &tab, "🗂 the build"], environment);
    assert_eq!(renamed.code, 0, "`zeno tab rename` failed: {}", renamed.errors);
    until(
        "the window to list the tab under the name it was given",
        || {
            let window = json_from(&run(&["window", "--json"], environment));
            window["tabs"].as_array().is_some_and(|tabs| {
                tabs.iter().any(|held| {
                    held["tab"] == json!(tab) && held["given_name"] == json!("🗂 the build")
                })
            })
        },
        // Asks the window again rather than remembering the last answer, because what a reader
        // needs is the row as it stands: a tab that kept its old name and a tab that has gone are
        // different bugs, and only one of them is about the rename.
        || {
            let window = json_from(&run(&["window", "--json"], environment));
            let row = window["tabs"]
                .as_array()
                .and_then(|tabs| tabs.iter().find(|held| held["tab"] == json!(tab)).cloned());
            match row {
                Some(row) => format!("the window still describes {tab} as {row}."),
                None => format!(
                    "the window describes no tab called {tab} at all, so the rename is not the \
                     first thing that went wrong here: {window}"
                ),
            }
        },
    );
    let colored = run(&["tab", "color", &tab, "cyan"], environment);
    assert_eq!(colored.code, 0, "`zeno tab color` failed: {}", colored.errors);
    until(
        "the window to report the tab's color",
        || {
            let window = json_from(&run(&["window", "--json"], environment));
            window["tabs"][0]["color"] == "cyan"
        },
        || run(&["window"], environment).out,
    );
    let listed = run(&["window"], environment);
    assert!(listed.out.lines().any(|line| line.contains(&tab) && line.contains("color=cyan")));
    tab
}

fn every_pane_says_since_when(environment: &[(&str, String)]) {
    let window = json_from(&run(&["window", "--json"], environment));
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is past 1970")
        .as_millis();
    for pane in window["panes"].as_array().cloned().unwrap_or_default() {
        let since_ms = u128::from(pane["state_since_ms"].as_u64().expect("integer milliseconds"));
        assert!(
            since_ms > now_ms - 3_600_000 && since_ms <= now_ms + 1_000,
            "`state_since_ms` should date recent activity in milliseconds since 1970: {pane}"
        );
        assert!(pane.get("since").is_none(), "{pane}");
        assert!(pane["context_generation"].is_u64(), "{pane}");
    }
}

/// What a pane's agent says about itself and a bell nobody heard reach both the plain window and
/// its JSON. The window is not focused, so nobody is looking and the bell marks the pane.
fn what_an_agent_says_and_a_bell_are_in_the_window(
    daemon: &Daemon,
    pane: &str,
    environment: &[(&str, String)],
) {
    let report = zeno_daemon_proto::pane_request::Report {
        pane: pane.to_string(),
        context_used: Some(64.0),
        context_tokens_update: Some(
            zeno_daemon_proto::pane_request::report::ContextTokensUpdate::ContextTokens(420_000),
        ),
        ..Default::default()
    };
    zeno_harness::requests::expect(
        &mut daemon.connect(),
        zeno_harness::requests::pane(zeno_daemon_proto::pane_request::Request::Report(report)),
        zeno_daemon_proto::Outcome::Done,
    );
    let rung = run(&["pane", "send", "--pane", pane, r"printf '\a'", "--enter"], environment);
    assert_eq!(rung.code, 0, "`zeno pane send` failed: {}", rung.errors);

    let described = until_some("the window to carry the agent's word and the bell", || {
        let window = json_from(&run(&["window", "--json"], environment));
        let panes = window["panes"].as_array().cloned().unwrap_or_default();
        let described = panes.into_iter().find(|described| described["pane"] == json!(pane))?;
        (described["rang"] == json!(true) && !described["facts"].is_null()).then_some(described)
    });
    assert_eq!(described["facts"]["context_used"], json!(64.0), "{described}");
    assert_eq!(described["facts"]["context_tokens"], json!(420_000), "{described}");
    assert!(
        described["last_input_at_ms"].as_u64().is_some(),
        "pane send updated last_input_at_ms: {described}"
    );
    assert_eq!(described["facts"]["waiting"], Value::Null, "nothing said is null: {described}");
    assert_eq!(described["unreadable"], json!(false), "{described}");
    assert_eq!(described["adapter"], Value::Null, "no agent, so no adapter: {described}");

    let plain = run(&["window"], environment);
    let callsign = described["callsign"].as_str().expect("the pane has a callsign");
    let line = plain.out.lines().find(|line| line.contains(callsign)).unwrap_or_default();
    assert!(line.contains("64% context") && line.contains("(bell)"), "{}", plain.out);
}

/// What a pane has printed, which nothing else in this surface answers.
///
/// Read after `pane send`, so there is something on the pane to find. The check is that the text
/// the pane was told to print comes back - not that the answer is byte-for-byte a terminal grid,
/// which it is not: a row wraps at the pane's width and the shell echoes the command as well as
/// running it, and pinning either would be pinning the daemon's rendering rather than this
/// surface.
fn a_pane_can_be_read_back(pane: &str, environment: &[(&str, String)]) {
    let read = until_some("the pane to have printed what it was told to", || {
        let read = run(&["pane", "read", "--pane", pane], environment);
        assert_eq!(read.code, 0, "`zeno pane read` failed: {}", read.errors);
        read.out.contains("told").then_some(read.out)
    });
    assert!(
        !read.contains('\u{1b}'),
        "a pane's text came back with escape codes in it, so anything matching on it has to \
         strip them first: {read:?}"
    );
    let found = run(&["pane", "read", "--pane", pane, "--find", "TOLD", "--json"], environment);
    assert_eq!(found.code, 0, "{}", found.errors);
    let found = json_from(&found);
    assert!(found["rows"].as_array().is_some_and(|rows| !rows.is_empty()));
    assert_eq!(found["alternate"], false);

    let described = json_from(&run(&["pane", "read", "--pane", pane, "--json"], environment));
    assert!(
        described["text"].as_str().is_some_and(|text| text.contains("told")),
        "`--json` and the plain answer describe different reads: {described}"
    );
    assert!(
        described["rows"].as_u64().is_some_and(|rows| rows > 0),
        "a read that came back with text says it holds no rows, so a caller cannot tell an \
         empty pane from a full one: {described}"
    );
    assert_eq!(
        described["truncated"],
        json!(false),
        "a pane that has printed two lines is reported as having more history than the read \
         reached, which is the answer that would make every read look partial: {described}"
    );

    // Fewer rows than the pane has, which is what an agent checking whether something finished
    // asks for. A ceiling rather than a count: the rows come off the bottom of the pane's grid
    // and the bottom of an idle pane is blank, so asking for one row can honestly answer with
    // none. What has to be true is that the cap held and the caller was told there is more.
    let fewer =
        json_from(&run(&["pane", "read", "--pane", pane, "--rows", "1", "--json"], environment));
    assert!(
        fewer["rows"].as_u64().is_some_and(|rows| rows <= 1),
        "a read asking for at most one row came back with more: {fewer}"
    );
    assert_eq!(
        fewer["truncated"],
        json!(true),
        "a read that stopped short of a pane's history did not say so, which is the answer that \
         would let a caller conclude it had read the whole pane: {fewer}"
    );
}

/// The open command returns the pane, which appears beside the terminal in the window report.
#[test]
fn msg_open_shows_a_conversation_and_window_says_so() {
    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let home = daemon.api().welcome().machine.as_ref().unwrap().source.clone().unwrap().daemon;
    let socket = daemon.root().join("command.sock").to_string_lossy().into_owned();
    accepted(&dispatch(request::Payload::Startup(Startup {
        config_path: daemon.zeno_config().to_string_lossy().into_owned(),
        command_socket_path: socket.clone(),
        ..Startup::default()
    })));
    accepted(&dispatch(request::Payload::OpenWindow(OpenWindow::default())));
    let join =
        zeno_daemon_proto::msg_request::Request::Join(zeno_daemon_proto::msg_request::Join {
            group: Some("review".to_string()),
            ..Default::default()
        });
    zeno_harness::requests::expect(
        &mut daemon.connect(),
        zeno_daemon_proto::request::Service::Msg(zeno_daemon_proto::MsgRequest {
            caller: Some(zeno_daemon_proto::msg_request::Caller::default()),
            request: Some(join),
        }),
        zeno_daemon_proto::Outcome::Done,
    );
    let outside = [("ZENO_SOCKET", socket)];

    // The window shows only a group it has heard the human is in, which the join's notice says.
    let opened =
        until_some("`zeno msg open` to show the group once the window has heard of it", || {
            let opened = run(&["msg", "open", "--group", "review", "--json"], &outside);
            (opened.code == 0).then_some(opened)
        });
    let opened = json_from(&opened);
    let conversation = opened["pane"].as_str().expect("open returns the pane ID");
    let callsign = opened["callsign"].as_str().expect("open returns the callsign");

    let described = json_from(&run(&["window", "--layout", "--json"], &outside));
    assert_eq!(opened["window"], described["name"]);
    assert_eq!(
        described["conversation"],
        json!({ "daemon": home, "group": "review" }),
        "the window does not say whose conversation it shows: {described}"
    );
    let panes = described["panes"].as_array().expect("the window lists its panes");
    assert_eq!(panes.len(), 2, "{described}");
    assert!(panes.iter().all(|pane| pane["on_screen"] == true), "{described}");
    let pane = panes.iter().find(|pane| pane["pane"] == conversation).unwrap();
    assert_eq!(pane["conversation"], described["conversation"]);
    assert_eq!(pane["frame"]["width"], 0.5);
    let plain = run(&["window", "--layout"], &outside);
    assert!(plain.out.contains(callsign) && plain.out.contains("review"), "{}", plain.out);
    let reopened = run(&["msg", "open", "--group", "review"], &outside);
    assert_eq!(reopened.out.trim(), callsign);

    // A conversation has no agent state to change, so a wait on one would never end.
    let waited =
        run(&["pane", "wait", "--pane", callsign, "--until", "idle", "--timeout", "5"], &outside);
    assert_eq!(waited.code, 1, "{}", waited.errors);
    assert!(
        waited.errors.contains(&format!("pane {callsign} is a conversation and has no terminal")),
        "{}",
        waited.errors
    );
}

/// How the tab on screen is arranged, which nothing else in the answer implies.
///
/// A person reading the plain output has the window in front of them. A script arranging one has
/// neither that nor any other way to tell how a tab is divided: `tabs[].daemons` says which
/// machines it holds panes on and not where each pane sits.
fn the_tab_on_screen_is_described(environment: &[(&str, String)]) {
    let window = json_from(&run(&["window", "--json"], environment));
    let tab = &window["tabs"][0];
    assert_eq!(
        window["showing"], tab["tab"],
        "the window says it is showing a tab the answer does not describe, so nothing can join \
         the two: {window}"
    );
    assert!(tab["layout"].is_object(), "the tab on screen does not say how it is arranged: {tab}");
    assert!(tab["zoomed"].is_null(), "nothing zoomed this tab: {tab}");
    let mut leaves = vec![&tab["layout"]];
    while let Some(node) = leaves.pop() {
        if node.get("axis").is_some() {
            leaves.extend([&node["first"], &node["second"]]);
            continue;
        }
        assert_eq!(
            node["daemon"], tab["daemons"][0],
            "a pane in the tree names a machine the tab does not say it holds panes on: {window}"
        );
    }
}

/// How the tab splits, and how big each pane came out.
///
/// The gap this closes: an agent asked to even out five panes could read that they existed and
/// which tab held them, and nothing about their arrangement - so it replayed its own split order
/// from memory, guessed at the shares, resized blind and asked a person to look (kan a_2KIH8WAnU).
/// Asserted here rather than only in the core because the arithmetic being right is worth nothing
/// if the numbers do not reach the command somebody types.
fn the_arrangement_is_readable(first: &str, made: &str, environment: &[(&str, String)]) {
    let window = json_from(&run(&["window", "--json"], environment));
    let layout = &window["tabs"][0]["layout"];
    assert_eq!(
        layout["axis"],
        json!("rows"),
        "the pane was made below the other, so the tab is one column of two - and the answer says \
         {layout}"
    );
    assert_eq!(
        (layout["first"]["pane"].clone(), layout["second"]["pane"].clone()),
        (json!(first), json!(made)),
        "a split down puts the new pane second, and the tree names them the other way or not at \
         all: {layout}"
    );

    let place = |pane: &str| -> (f64, f64, f64, f64) {
        let row = window["panes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["pane"] == json!(pane))
            .unwrap_or_else(|| panic!("the window lists no pane called {pane}: {window}"));
        let rect = &row["rect"];
        assert!(
            rect.is_object(),
            "{pane} is on screen and has no rect, so nothing can tell how big it is: {row}"
        );
        let at = |key: &str| rect[key].as_f64().unwrap_or_else(|| panic!("{key} is not a number"));
        (at("x"), at("y"), at("width"), at("height"))
    };
    let (top_x, top_y, top_width, top_height) = place(first);
    let (below_x, below_y, below_width, below_height) = place(made);

    // Fractions of the window, so a one-column tab fills it: two panes stacked are each full
    // width, and between them they cover it top to bottom with no gap and no overlap.
    for (name, width) in [(first, top_width), (made, below_width)] {
        assert!(
            (width - 1.0).abs() < 0.001,
            "{name} is the only pane across the window and is {width} of it wide: {window}"
        );
    }
    assert!(
        top_x.abs() < 0.001 && top_y.abs() < 0.001 && below_x.abs() < 0.001,
        "a pane's place is measured from the top left of the window, and these are not: {window}"
    );
    assert!(
        (below_y - top_height).abs() < 0.001,
        "the lower pane starts at {below_y} and the upper one ends at {top_height}, so the two \
         either overlap or leave a strip nothing is drawing: {window}"
    );
    assert!(
        (top_height + below_height - 1.0).abs() < 0.001,
        "two stacked panes fill the window between them, and these cover {}: {window}",
        top_height + below_height
    );

    // A pane nobody is drawing has no place, which is a different answer from a place of no size.
    for row in window["panes"].as_array().into_iter().flatten() {
        assert_eq!(
            row["rect"].is_null(),
            row["on_screen"] == json!(false),
            "`rect` and `on_screen` disagree about whether this pane is being drawn: {row}"
        );
    }
}

/// Where every pane sits and how big it is, drawn for a person and spelled out for an agent.
///
/// The tab here is one column of two, the second made below the first, so the drawing is two
/// boxes stacked with a tee between them, and the two frames tile the tab top to bottom. The
/// sizes are the daemon's: nothing is drawing these panes, so each is the size it was made at,
/// which is a size rather than an unknown.
fn the_layout_is_drawn_and_sized(first: &str, made: &str, environment: &[(&str, String)]) {
    let window = json_from(&run(&["window", "--layout", "--json"], environment));
    let tab = &window["tabs"][0];
    assert_eq!(
        tab["layout"]["axis"],
        json!("rows"),
        "every tab carries its arrangement under --layout: {tab}"
    );
    let row = |pane: &str| -> Value {
        window["panes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["pane"] == json!(pane))
            .cloned()
            .unwrap_or_else(|| panic!("the window lists no pane called {pane}: {window}"))
    };
    let (top, below) = (row(first), row(made));
    for pane in [&top, &below] {
        assert!(
            pane["cells"]["cols"].as_u64().is_some_and(|cols| cols > 0)
                && pane["cells"]["rows"].as_u64().is_some_and(|rows| rows > 0),
            "every pane says how big its terminal is: {pane}"
        );
    }
    let height = |pane: &Value| pane["frame"]["height"].as_f64().unwrap_or_default();
    assert!(
        (height(&top) + height(&below) - 1.0).abs() < 0.001
            && (below["frame"]["y"].as_f64().unwrap_or_default() - height(&top)).abs() < 0.001,
        "two stacked panes' frames tile their tab top to bottom: {top} {below}"
    );

    let plain = json_from(&run(&["window", "--json"], environment));
    assert!(
        plain["panes"][0].get("cells").is_none() && plain["panes"][0].get("frame").is_none(),
        "without --layout nothing was asked of the daemons, so nothing is said: {plain}"
    );

    let drawn =
        run(&["window", "--layout"], &[environment, &[("COLUMNS", "72".to_string())]].concat());
    assert_eq!(drawn.code, 0, "`zeno window --layout` failed: {}", drawn.errors);
    assert!(
        [&top, &below].iter().all(|pane| {
            pane["callsign"].as_str().is_some_and(|callsign| drawn.out.contains(callsign))
        }) && drawn.out.contains('├'),
        "the drawing names both panes and divides them:\n{}",
        drawn.out
    );
    let widest =
        drawn.out.lines().filter(|line| line.contains('│')).map(UnicodeWidthStr::width).max();
    assert_eq!(widest, Some(72), "the drawing is as wide as COLUMNS says:\n{}", drawn.out);
    eprintln!("{}", drawn.out);
}

/// Making a tab uneven, and putting it back in one command.
///
/// The whole of what kan a_2KIH8WAnU asked for, end to end: an agent with no eyes evens out the
/// panes in a tab without working out a single share, and reads back from the same answer whether
/// it happened. Both halves have to be here, because either alone is what the card already had -
/// numbers nothing acts on, or a command nothing can check.
///
/// Sizes are compared with room around them rather than exactly: the shares themselves are the
/// core's arithmetic, pinned by `zeno-core/tests/equalize.rs`, and what this proves is that the
/// divider moved and came back. The tolerance is well under the difference the resize makes, so
/// a divider that did not move still fails.
fn an_uneven_tab_is_evened_out(first: &str, made: &str, environment: &[(&str, String)]) {
    let height = |pane: &str, window: &Value| -> f64 {
        window["panes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["pane"] == json!(pane))
            .and_then(|row| row["rect"]["height"].as_f64())
            .unwrap_or_else(|| panic!("no pane called {pane} with a place: {window}"))
    };

    let grown = run(&["pane", "resize", "--pane", first, "--down", "--by", "0.25"], environment);
    assert_eq!(grown.code, 0, "`zeno pane resize` failed: {}", grown.errors);
    let uneven = until_some("the divider to have moved", || {
        let window = json_from(&run(&["window", "--json"], environment));
        (height(first, &window) > 0.6).then_some(window)
    });
    // Stated rather than implied by what follows: if the tab were already even the equalize
    // below would pass by doing nothing at all.
    assert!(
        height(first, &uneven) - height(made, &uneven) > 0.2,
        "the tab is not uneven enough for evening it out to prove anything: {uneven}"
    );

    let evened = run(&["pane", "resize", "--pane", first, "--equalize"], environment);
    assert_eq!(evened.code, 0, "`zeno pane resize --equalize` failed: {}", evened.errors);
    assert!(
        evened.out.is_empty(),
        "an equalize that worked says nothing, like every other request that answers ok: {:?}",
        evened.out
    );
    let settled = until_some("the panes to be evened out", || {
        let window = json_from(&run(&["window", "--json"], environment));
        ((height(first, &window) - height(made, &window)).abs() < 0.1).then_some(window)
    });
    for pane in [first, made] {
        let share = height(pane, &settled);
        assert!(
            (share - 0.5).abs() < 0.1,
            "{pane} is one of two panes stacked in an evened-out tab and has {share} of its \
             height: {settled}"
        );
    }
}

/// The keyboard moves by a direction and by a number, neither of which names a pane.
///
/// The read half of this has printed a `place` for every pane since tabs were named, and nothing
/// consumed it - so a script could read the number the sidebar draws and had no way to act on it.
/// Stepping is the other half of the same gap: `zeno window` lists panes in an order, and until
/// now walking that order meant reading it again after every move.
fn the_keyboard_steps_without_being_given_a_name(
    first: &str,
    made: &str,
    environment: &[(&str, String)],
) {
    let focused = run(&["focus", first], environment);
    assert_eq!(focused.code, 0, "`zeno focus` failed: {}", focused.errors);

    let stepped = run(&["focus", "--next"], environment);
    assert_eq!(stepped.code, 0, "`zeno focus --next` failed: {}", stepped.errors);
    let landed = until_some("the keyboard to land on the pane after the one it was on", || {
        let window = json_from(&run(&["window", "--json"], environment));
        let keyboard = window["keyboard"].as_str()?.to_string();
        (keyboard != first).then_some(keyboard)
    });
    assert_eq!(
        landed, made,
        "`focus --next` walks the panes in the order `zeno window` lists them, and from {first} \
         the next one is {made} - it landed on {landed}"
    );

    // The number drawn beside the row, sent back as the number it is. Read out of the answer
    // rather than assumed to be 1, because a place is a position in the whole window's pane order
    // and this test is not the only thing that has made panes.
    let window = json_from(&run(&["window", "--json"], environment));
    let place = window["panes"]
        .as_array()
        .and_then(|panes| panes.iter().find(|pane| pane["pane"] == json!(first)).cloned())
        .and_then(|pane| pane["place"].as_u64())
        .unwrap_or_else(|| panic!("the window describes no pane called {first}: {window}"));

    let numbered = run(&["focus", "--place", &place.to_string()], environment);
    assert_eq!(numbered.code, 0, "`zeno focus --place` failed: {}", numbered.errors);
    until(
        "the keyboard to land on the pane at the place the answer gave it",
        || json_from(&run(&["window", "--json"], environment))["keyboard"] == json!(first),
        || {
            format!(
                "place {place} is {first} in the answer, and the keyboard is on {}",
                json_from(&run(&["window", "--json"], environment))["keyboard"]
            )
        },
    );
}

/// A tab is made from a script, with something already running in it.
///
/// The other way to make a pane, and the one a script could not reach: splitting was the only
/// route, so anything that did not belong in this tab had nowhere to go. `--run` is asserted off
/// the filesystem for the reason `pane send` is - and because it is the half that proves a tab is
/// equipped the way a split is, rather than made and left bare for the caller to race.
fn a_tab_is_made_and_equipped(daemon: &Daemon, environment: &[(&str, String)]) -> (String, String) {
    let ran = daemon.root().join("tabbed.txt");
    let made = run(
        &["tab", "new", "--run", &format!("printf 'tabbed' > {}", ran.display()), "--name", "🤖 B"],
        environment,
    );
    assert_eq!(made.code, 0, "`zeno tab new` failed: {}", made.errors);
    // The pane rather than the tab, because the pane is what the next line of a script sends
    // into, and by its callsign, as `pane new` names one.
    let called = made.out.trim().to_string();
    until_file(&ran, "the command `tab new --run` carried to have run in the tab's pane");

    until_some("the window to describe the tab that pane is in", || {
        let window = json_from(&run(&["window", "--json"], environment));
        let held =
            window["panes"].as_array()?.iter().find(|held| held["callsign"] == json!(called))?;
        let tab = (held["name"] == json!("🤖 B")).then(|| held["tab"].as_str())??;
        Some((held["pane"].as_str()?.to_string(), tab.to_string()))
    })
}

/// A pane moves to another tab, and what was running in it goes on running.
///
/// The gap the card is about: `pane new` can build any arrangement, and nothing could change one
/// that already existed. Getting the split order wrong was correctable only by closing panes and
/// making them again, which ends whatever they were doing - the opposite of what a daemon-owned
/// pane tree is for.
///
/// Asserted across tabs rather than within one because the two outcomes are told apart by where
/// the panes are, and only this one moves a pane somewhere it was not.
fn a_pane_moves_to_another_tab(
    pane: &str,
    onto: &str,
    destination: &str,
    environment: &[(&str, String)],
) {
    let moved = run(&["pane", "move", "--pane", pane, "--onto", onto], environment);
    assert_eq!(moved.code, 0, "`zeno pane move` failed: {}", moved.errors);
    until(
        "the window to show the pane in the tab it was moved to",
        || {
            let window = json_from(&run(&["window", "--json"], environment));
            window["panes"].as_array().is_some_and(|panes| {
                panes
                    .iter()
                    .any(|held| held["pane"] == json!(pane) && held["tab"] == json!(destination))
            })
        },
        || {
            let window = json_from(&run(&["window", "--json"], environment));
            let row = window["panes"]
                .as_array()
                .and_then(|panes| panes.iter().find(|held| held["pane"] == json!(pane)).cloned());
            match row {
                Some(row) => {
                    format!("{pane} should be in {destination} and the window says {row}.")
                }
                None => format!(
                    "the window describes no pane called {pane} at all, so the move did not \
                     merely go to the wrong tab: {window}"
                ),
            }
        },
    );
}

/// A command that made nothing prints nothing.
///
/// `pane new` is the one command whose answer is a pane name, and that is what makes the next line
/// of a script possible. Every other command has to stay silent, or a script reading one is handed
/// a name for something it did not create - which it would then go and address. Found in the
/// running app: a rename printed the pane it had renamed, because the daemon answers a rename with
/// the same pane payload it answers a split with.
fn only_making_a_pane_prints_a_pane(pane: &str, tab: &str, environment: &[(&str, String)]) {
    for argv in [
        vec!["pane", "rename", "--pane", pane, "🤖 renamed"],
        vec!["zoom", pane],
        vec!["zoom", "--off"],
        vec!["focus", pane],
        vec!["focus", "--next"],
        vec!["tab", "focus", tab],
        vec!["tab", "focus", "--next"],
        vec!["tab", "rename", "--tab", tab, "🗂 renamed"],
        vec!["pane", "resize", "--pane", pane, "--right"],
        vec!["pane", "reattach", "--pane", pane],
        vec!["sidebar"],
        vec!["font", "larger"],
        vec!["font", "reset"],
        vec!["reload"],
    ] {
        let quiet = run(&argv, environment);
        assert_eq!(quiet.code, 0, "`zeno {}` failed: {}", argv.join(" "), quiet.errors);
        assert!(
            quiet.out.is_empty(),
            "`zeno {}` printed {:?}. Only a command that made a pane may print one, or \
             `pane=$(zeno ...)` starts working by accident on commands that made nothing.",
            argv.join(" "),
            quiet.out
        );
    }
}

/// A refusal an agent can act on, and an exit code a script can branch on.
///
/// Worth its own check because the failure is quiet: a CLI that exits zero having done nothing
/// makes a broken script look like a window that ignored it.
fn a_mistyped_flag_is_refused_and_says_what_was_meant(environment: &[(&str, String)]) {
    let refused = run(&["pane", "new", "--focused"], environment);
    assert_eq!(
        refused.code, 2,
        "a command line that could not be read should exit 2, and exited {}. stderr:\n{}",
        refused.code, refused.errors
    );
    assert!(
        refused.errors.contains("--focus"),
        "the refusal for `--focused` does not mention `--focus`, so whoever typed it has to go \
         and read the help:\n{}",
        refused.errors
    );
    assert!(
        refused.out.is_empty(),
        "a refusal was written to stdout, where a script reading an answer would find it: {:?}",
        refused.out
    );
}

/// No window, and nothing guessed about it.
///
/// The state every caller outside a pane starts in, and the one where a wrong answer is worst: a
/// CLI that picked whichever socket it found first would drive a window nobody meant.
fn with_no_window_to_ask_nothing_is_guessed(root: &Path) {
    let empty = root.join("no-zeno-here");
    std::fs::create_dir_all(empty.join("state")).expect("a scratch directory can be made");
    let asked = run(&["window"], &[("ZENO_HOME", empty.to_string_lossy().into_owned())]);
    assert_eq!(
        asked.code, 3,
        "with no window to ask this should exit 3, distinct from a refusal - a script retries one \
         and not the other. Got {} with stderr:\n{}",
        asked.code, asked.errors
    );
    assert!(
        asked.errors.contains("--socket"),
        "the refusal does not say what to do about it, and there is something to do:\n{}",
        asked.errors
    );
}

struct Ran {
    code: i32,
    out: String,
    errors: String,
}

/// The real binary, with an environment that says exactly what it is being given.
fn run(argv: &[&str], environment: &[(&str, String)]) -> Ran {
    run_reading(argv, environment, b"")
}

/// The same, with `input` on its stdin.
fn run_reading(argv: &[&str], environment: &[(&str, String)], input: &[u8]) -> Ran {
    let output = run_process(argv, environment, input);
    Ran {
        code: output.status.code().unwrap_or(-1),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
        errors: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn run_process(
    argv: &[&str],
    environment: &[(&str, String)],
    input: &[u8],
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeno"));
    command
        .args(argv)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in environment {
        command.env(name, value);
    }
    let mut child =
        command.spawn().unwrap_or_else(|error| panic!("the zeno binary could not be run: {error}"));
    child
        .stdin
        .take()
        .expect("stdin was asked to be piped")
        .write_all(input)
        .expect("the zeno binary takes its stdin");
    child
        .wait_with_output()
        .unwrap_or_else(|error| panic!("the zeno binary could not be run: {error}"))
}

fn json_from(ran: &Ran) -> Value {
    assert_eq!(ran.code, 0, "`zeno window --json` failed: {}", ran.errors);
    serde_json::from_str(&ran.out).unwrap_or_else(|error| {
        panic!("`zeno --json` wrote something that is not JSON ({error}): {:?}", ran.out)
    })
}

/// Dispatches straight into the core, for the two things only the app can do.
///
/// Startup and open are the shell's job, so they arrive over the C ABI rather than the socket -
/// there is no endpoint to dial until the first of them has been answered.
fn dispatch(payload: request::Payload) -> Response {
    let bytes = Request::new(payload).encode_to_vec();
    let reply = zeno::dispatch(&bytes);
    Response::decode(reply.as_slice()).expect("the core answers with a response this build knows")
}

fn accepted(response: &Response) {
    if let Some(response::Payload::Failure(failure)) = &response.payload {
        panic!("the core refused: {}", failure.reason);
    }
}

/// The callsign `zeno window --json` gives the pane with id `id`.
fn callsign(window: &Value, id: &str) -> String {
    let panes = window["panes"].as_array().cloned().unwrap_or_default();
    let pane = panes.into_iter().find(|pane| pane["pane"] == json!(id));
    pane.and_then(|pane| pane["callsign"].as_str().map(str::to_string))
        .unwrap_or_else(|| panic!("{id} has no callsign in {window}"))
}

/// The id `zeno window --json` gives the pane called `callsign`, once it lists one.
fn id_of(window: &Value, callsign: &str) -> Option<String> {
    let panes = window["panes"].as_array()?;
    let pane = panes.iter().find(|pane| pane["callsign"] == json!(callsign))?;
    pane["pane"].as_str().map(str::to_string)
}

#[test]
fn pane_move_to_a_named_tab_uses_the_windows_keyboard_when_no_pane_is_named() {
    use zeno_harness::requests::{create, in_new_tab, make};

    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    let mut environment = canvas_window(&daemon, &daemon.zeno_config());
    let pane = environment.pop().expect("the focused pane").1;
    let tab = if pane == "p1" { "t2" } else { "t1" };
    environment.push(("ZENO_DAEMON_SOCKET", daemon.socket_path().to_string_lossy().into_owned()));

    let moved = run(&["pane", "move", "--tab", tab], &environment);
    assert_eq!(moved.code, 0, "{}", moved.errors);
    until(
        "the window to show the focused pane in the requested tab",
        || {
            json_from(&run(&["window", "--json"], &environment))["panes"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["pane"] == pane && row["tab"] == tab))
        },
        String::new,
    );
}

/// Going to a pane shows it wherever it is, and the CLI asks the window even where the daemon
/// keeps a workspace that could be asked instead (docs/cli/agents.md, "Out of sight").
#[test]
fn focusing_a_hidden_pane_brings_it_back_into_the_window() {
    use zeno_harness::requests::{create, in_new_tab, make};

    let _turn = zeno::testing::fresh_session();
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", in_new_tab("t2")));
    let mut environment = canvas_window(&daemon, &daemon.zeno_config());
    environment.retain(|(name, _)| *name != "ZENO_PANE");
    environment.push(("ZENO_DAEMON_SOCKET", daemon.socket_path().to_string_lossy().into_owned()));
    let row = |pane: &str| -> Value {
        let window = json_from(&run(&["window", "--json"], &environment));
        let rows = window["panes"].as_array().cloned().unwrap_or_default();
        rows.into_iter().find(|row| row["pane"] == json!(pane)).unwrap_or(Value::Null)
    };

    let hid = run(&["pane", "hide", "p2"], &environment);
    assert_eq!(hid.code, 0, "{}", hid.errors);
    until("the window to list p2 as hidden", || row("p2")["layout"] == "hidden", String::new);

    let focused = run(&["focus", "p2"], &environment);
    assert_eq!(focused.code, 0, "{}", focused.errors);
    until(
        "p2 to be back in the window with the keyboard",
        || {
            row("p2")["layout"] == "tiled"
                && json_from(&run(&["window", "--json"], &environment))["keyboard"] == "p2"
        },
        || format!("{}", row("p2")),
    );
}
