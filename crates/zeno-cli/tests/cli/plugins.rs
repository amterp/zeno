//! `zeno plugin check` and `zeno plugin test`, run as a person runs them: the binary, a
//! plugin on disk, and what it printed and exited with.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

fn toy() -> PathBuf {
    conformance::repo_root().join("crates/zeno-lua/tests/plugins/toy")
}

/// A plugin written to a scratch directory called `scratch`, as `MANIFEST` names it, which goes
/// when this does.
struct Scratch(PathBuf);

impl Scratch {
    fn plugin(files: &[(&str, &str)]) -> Scratch {
        Scratch::named("scratch", files)
    }

    fn named(directory: &str, files: &[(&str, &str)]) -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "zeno-plugin-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        for (file, text) in files {
            let path = root.join(directory).join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        std::fs::create_dir_all(root.join(directory)).unwrap();
        Scratch(root.join(directory))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

fn zeno(verb: &str, path: &Path, more: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["plugin", verb])
        .arg(path)
        .args(more)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .expect("the zeno binary runs");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

const MANIFEST: &str = "name = \"scratch\"\nversion = \"0.1.0\"\napi = \"0.3\"\n";
const BROKEN_LINK_RULE: &str =
    "\nzeno.link_rule{ id = 'broken', pattern = '([', url = 'https://example.com/' }";

#[test]
fn check_lists_what_a_plugin_registers_and_exits_zero() {
    let (code, out, errors) = zeno("check", &toy(), &[]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.starts_with("toy 0.1.0\n  listeners: 7\n"), "{out}");
    assert!(out.contains("    toy.greet at init.lua:"), "{out}");
    assert!(out.ends_with("\nok\n"), "{out}");

    let (code, out, _) = zeno("check", &toy(), &["--json"]);
    let document: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(code, 0);
    assert_eq!((&document["plugin"], &document["ok"]), (&"toy".into(), &true.into()));
    assert_eq!(document["commands"][0]["handler"], "toy");
}

#[test]
fn check_names_each_problem_and_exits_one() {
    let broken = Scratch::plugin(&[
        ("plugin.toml", MANIFEST),
        ("init.lua", "zeno.on('pane.exploded', print)"),
        ("lib/half.lua", "return {"),
    ]);
    let (code, out, _) = zeno("check", &broken.0, &[]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("error: lib/half.lua:1:"), "{out}");
    assert!(out.contains("error: init.lua:1: zeno.on: `pane.exploded` is not a kind"), "{out}");
    assert!(out.ends_with("\nfailed\n"), "{out}");
}

#[test]
fn check_refuses_an_unclosed_link_pattern_at_its_source_line() {
    let broken = Scratch::named("home", &[("init.lua", BROKEN_LINK_RULE)]);
    let (code, out, _) = zeno("check", &broken.0.join("init.lua"), &[]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("init.lua:2:") && out.contains("link rule `broken`"), "{out}");
    assert!(out.contains("(["), "{out}");
}

#[test]
fn check_accepts_link_patterns_supported_by_oniguruma() {
    let home = Scratch::named(
        "home",
        &[(
            "init.lua",
            r#"zeno.link_rule{ id = 'build', pattern = '(?<=build-)[0-9]+', url = 'https://example.com/' }
zeno.link_rule{ id = 'json', pattern = '{"id":([0-9]+)}', url = 'https://example.com/' }"#,
        )],
    );
    let (code, out, error) = zeno("check", &home.0.join("init.lua"), &[]);
    assert_eq!((code, error.as_str()), (0, ""), "{out}");
}

#[test]
fn check_refuses_a_directory_named_otherwise_than_its_plugin() {
    let manifest = "name = \"model_compaction\"\napi = \"0.3\"\n";
    let hyphenated =
        Scratch::named("model-compaction", &[("plugin.toml", manifest), ("init.lua", "")]);
    let (code, out, errors) = zeno("check", &hyphenated.0, &[]);
    assert_eq!((code, out.as_str()), (1, ""), "{errors}");
    assert!(errors.contains("the directory `model-compaction` is not a plugin name"), "{errors}");
    assert!(errors.contains("call the directory `model_compaction`"), "{errors}");

    let renamed =
        Scratch::named("model_compaction", &[("plugin.toml", manifest), ("init.lua", "")]);
    let (code, out, errors) = zeno("check", &renamed.0, &[]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
}

#[test]
fn a_path_that_holds_no_plugin_is_refused_on_stderr() {
    let empty = Scratch::plugin(&[("notes.txt", "nothing here")]);
    for path in [empty.0.clone(), empty.0.join("missing")] {
        let (code, out, errors) = zeno("check", &path, &[]);
        assert_eq!((code, out.as_str()), (1, ""), "{errors}");
        assert!(errors.starts_with("zeno: "), "{errors}");
    }
    let unnamed =
        Scratch::plugin(&[("plugin.toml", "version = \"1\"\napi = \"0.3\"\n"), ("init.lua", "")]);
    let (code, _, errors) = zeno("test", &unnamed.0, &[]);
    assert_eq!(code, 1);
    assert!(errors.contains("plugin.toml: it has no `name`"), "{errors}");
}

#[test]
fn test_prints_a_line_per_case_and_exits_zero_when_all_pass() {
    let (code, out, errors) = zeno("test", &toy(), &[]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.contains("ok    tests/compaction.lua: compacts once per crossing\n"), "{out}");
    assert!(out.ends_with("20 passed, 0 failed\n"), "{out}");
}

#[test]
fn a_failing_case_exits_one_and_says_where_it_failed() {
    let failing = Scratch::plugin(&[
        ("plugin.toml", MANIFEST),
        (
            "init.lua",
            "zeno.on('pane.opened', function(ev) zeno.pane(ev.pane):compact{ operation = 'full' } end)",
        ),
        (
            "tests/cases.lua",
            "local t = require('zeno.test')\n\
             t.case('passes', function() t.pane{} t.expect_intent{ intent = 'compact' } end)\n\
             t.case('fails', function()\n  print('about to fail')\n  t.pane{}\n  t.expect_no_intent()\nend)\n",
        ),
    ]);
    let (code, out, _) = zeno("test", &failing.0, &[]);
    assert_eq!(code, 1, "{out}");
    assert_eq!(
        out,
        "ok    tests/cases.lua: passes\n\
         FAIL  tests/cases.lua: fails\n      \
         tests/cases.lua:6: expected no intent, and the plugin asked for \
         {\"intent\":\"compact\",\"operation\":\"full\",\"pane\":\"p1\",\"submission\":1}\n      \
         printed: about to fail\n\
         1 passed, 1 failed\n"
    );

    let (code, out, _) = zeno("test", &failing.0, &["--json"]);
    let document: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(code, 1);
    assert_eq!(
        (&document["ok"], &document["passed"], &document["failed"]),
        (&false.into(), &1.into(), &1.into())
    );
    assert_eq!(document["files"][0]["cases"][1]["output"][0], "about to fail");
}

/// A lone `init.lua` is tested and checked as Zeno pushes it, with the `.lua` beside it, its
/// `tests/*.lua` run, and the tests a person names run in their place.
#[test]
fn a_lone_init_lua_is_tested_with_what_is_beside_it() {
    let case = |name: &str| {
        format!(
            "local t = require('zeno.test')\n\
             t.case('{name}', function() t.eq(require('helpers').greeting, 'hi') end)\n"
        )
    };
    let (first, second) = (case("first"), case("second"));
    let home = Scratch::named(
        "home",
        &[
            ("init.lua", "local helpers = require('helpers')\n"),
            ("helpers.lua", "return { greeting = 'hi' }\n"),
            ("tests/first.lua", &first),
            ("tests/second.lua", &second),
            ("plugins/broken/init.lua", "this is not Lua"),
        ],
    );
    let init = home.0.join("init.lua");
    let (code, out, errors) = zeno("test", &init, &[]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.contains("ok    tests/first.lua: first\n"), "{out}");
    assert!(out.ends_with("2 passed, 0 failed\n"), "{out}");

    let named = home.0.join("tests/second.lua");
    let (code, out, _) = zeno("test", &home.0, &[named.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out, format!("ok    {}: second\n1 passed, 0 failed\n", named.display()));

    let (code, out, errors) = zeno("check", &init, &[]);
    assert_eq!((code, errors.as_str()), (0, ""), "{out}");
    assert!(out.starts_with("user"), "{out}");

    let untested = Scratch::named("bare", &[("init.lua", "")]);
    let (code, out, _) = zeno("test", &untested.0.join("init.lua"), &[]);
    assert_eq!(code, 1, "{out}");
    let beside = untested.0.join("init.lua");
    assert!(
        out.contains(&format!(
            "No test ran: found no t.case in tests/*.lua beside {}.",
            beside.display()
        )),
        "{out}"
    );
}

#[test]
fn a_plugin_with_no_test_cases_has_not_passed() {
    let untested = Scratch::plugin(&[("plugin.toml", MANIFEST), ("init.lua", "")]);
    let (code, out, _) = zeno("test", &untested.0, &[]);
    assert_eq!(code, 1);
    assert!(out.starts_with("No test ran:"), "{out}");

    let broken = Scratch::plugin(&[
        ("plugin.toml", MANIFEST),
        ("init.lua", ""),
        ("tests/cases.lua", "local t = require('zeno.test')\nt.pane{}\n"),
    ]);
    let (code, out, _) = zeno("test", &broken.0, &[]);
    assert_eq!(code, 1);
    assert!(
        out.contains(
            "FAIL  tests/cases.lua\n      tests/cases.lua:2: this is called inside a t.case"
        ),
        "{out}"
    );
}

#[test]
fn list_status_disable_enable_and_forget_ask_the_daemon() {
    let manifest = "name = \"fixture\"\nversion = \"1.2.0\"\napi = \"0.3\"\n";
    let init = "zeno.on('pane.opened', function() end)";
    let files: &[(&str, &str)] = &[("plugin.toml", manifest), ("init.lua", init)];
    let daemon = zeno_harness::Daemon::start_with_plugins(
        zeno_harness::built_daemon(),
        &[("fixture", files)],
    );
    let home = daemon.root().join("home");
    let zeno = |arguments: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(arguments)
            .env_clear()
            .env("HOME", &home)
            .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs");
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (output.status.code().unwrap_or(-1), text(&output.stdout), text(&output.stderr))
    };

    let (code, out, errors) = zeno(&["--json", "plugin", "list"]);
    assert_eq!(code, 0, "{errors}");
    let said: serde_json::Value = serde_json::from_str(&out).expect("JSON");
    let fixture = &said["plugins"][0];
    assert_eq!(
        (&fixture["name"], &fixture["version"], &fixture["source"], &fixture["health"]),
        (&"fixture".into(), &"1.2.0".into(), &"built-in".into(), &"running".into())
    );
    assert_eq!(fixture["machine"], "this machine");

    let (code, out, errors) = zeno(&["plugin", "status", "fixture"]);
    assert_eq!(code, 0, "{errors}");
    assert!(out.contains("1 listener, 0 timers, 0 actions, 0 commands"), "{out}");

    let (code, out, errors) = zeno(&["plugin", "disable", "fixture"]);
    assert_eq!(code, 0, "{errors}");
    assert!(out.contains("disabled") && out.contains("zeno plugin enable fixture"), "{out}");
    let (code, out, errors) = zeno(&["plugin", "enable", "fixture"]);
    assert_eq!(code, 0, "{errors}");
    assert!(out.contains("running"), "{out}");

    let (code, _, errors) = zeno(&["plugin", "forget", "fixture"]);
    assert_eq!(code, 1, "forgetting an installed plugin's state was not refused");
    assert!(errors.contains("is installed"), "{errors}");
    let (code, _, errors) = zeno(&["plugin", "status", "nope"]);
    assert_ne!(code, 0);
    assert!(errors.contains("no plugin `nope`"), "{errors}");

    let (code, _, errors) = zeno(&["plugin", "disable"]);
    assert_eq!(code, 2, "disable with neither a name nor --all-user was taken: {errors}");
}

/// A window attached to two daemons lists the plugins of both, each under its machine.
#[test]
fn list_asks_every_daemon_the_window_is_attached_to() {
    let plugin = |name: &str| {
        let manifest = format!("name = \"{name}\"\nversion = \"1.0.0\"\napi = \"0.3\"\n");
        (name.to_string(), manifest)
    };
    let (laptop_name, laptop_manifest) = plugin("laptop_side");
    let (devenv_name, devenv_manifest) = plugin("devenv_side");
    let laptop_files: &[(&str, &str)] = &[("plugin.toml", &laptop_manifest), ("init.lua", "")];
    let devenv_files: &[(&str, &str)] = &[("plugin.toml", &devenv_manifest), ("init.lua", "")];
    let laptop = zeno_harness::Daemon::start_with_plugins(
        zeno_harness::built_daemon(),
        &[(laptop_name.as_str(), laptop_files)],
    );
    let devenv = zeno_harness::Daemon::start_with_plugins(
        zeno_harness::built_daemon(),
        &[(devenv_name.as_str(), devenv_files)],
    );

    let app = window_over(&laptop, &devenv);
    let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["--json", "plugin", "list"])
        .env_clear()
        .env("HOME", laptop.root().join("home"))
        .env("ZENO_SOCKET", &app)
        .stdin(Stdio::null())
        .output()
        .expect("the zeno binary runs");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{errors}");
    let said: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON");
    let listed: Vec<(&str, &str)> = said["plugins"]
        .as_array()
        .expect("a list of plugins")
        .iter()
        .map(|plugin| (plugin["machine"].as_str().unwrap(), plugin["name"].as_str().unwrap()))
        .collect();
    assert_eq!(listed, [("this machine", "laptop_side"), ("devenv", "devenv_side")]);
}

/// `--no-window` asks this machine's daemon alone, though a window attached to another is up.
#[test]
fn no_window_leaves_the_daemons_a_window_holds_alone() {
    use zeno_harness::{Daemon, built_daemon};
    let files = [("plugin.toml", MANIFEST), ("init.lua", "")];
    let start = || Daemon::start_with_plugins(built_daemon(), &[("scratch", &files)]);
    let (laptop, devenv) = (start(), start());
    let app = window_over(&laptop, &devenv);
    let zeno = |words: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
            .args(words)
            .env_clear()
            .env("HOME", laptop.root().join("home"))
            .env("ZENO_SOCKET", &app)
            .env("ZENO_DAEMON_SOCKET", laptop.socket_path())
            .stdin(Stdio::null())
            .output()
            .expect("the zeno binary runs");
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code(), said, String::from_utf8_lossy(&output.stderr).into_owned())
    };
    let listed = |words: &[&str]| {
        let (code, said, errors) = zeno(words);
        assert_eq!(code, Some(0), "{errors}");
        let said: serde_json::Value = serde_json::from_str(&said).expect("JSON");
        let plugins = said["plugins"].as_array().expect("a list of plugins").iter();
        plugins
            .map(|plugin| {
                [&plugin["machine"], &plugin["health"]].map(|v| v.as_str().unwrap().to_string())
            })
            .collect::<Vec<[String; 2]>>()
    };
    let on = |machine: &str, health: &str| [machine.to_string(), health.to_string()];

    assert_eq!(
        listed(&["--no-window", "--json", "plugin", "list"]),
        [on("this machine", "running")]
    );
    let (code, shown, errors) = zeno(&["--no-window", "plugin", "show", "scratch"]);
    assert_eq!(code, Some(0), "{errors}");
    assert!(!shown.contains("devenv"), "{shown}");
    let (code, logged, errors) = zeno(&["--no-window", "plugin", "logs", "scratch"]);
    assert_eq!(code, Some(0), "{errors}");
    assert!(!logged.contains("devenv"), "{logged}");

    let (code, _, errors) = zeno(&["--no-window", "plugin", "disable", "scratch"]);
    assert_eq!(code, Some(0), "{errors}");
    assert_eq!(
        listed(&["--json", "plugin", "list"]),
        [on("this machine", "disabled"), on("devenv", "running")]
    );

    for words in [
        &["--no-window", "plugin", "show", "scratch", "--daemon", "devenv"][..],
        &["--no-window", "plugin", "logs", "scratch", "--daemon", "devenv"],
        &["--no-window", "plugin", "stop", "scratch", "--daemon", "devenv"],
    ] {
        let (code, _, errors) = zeno(words);
        assert_eq!(code, Some(1), "{words:?}: {errors}");
        assert!(errors.contains("needs an open Zeno window"), "{words:?}: {errors}");
    }
}

/// From a pane, whose environment names its own Zeno's app and daemon.
#[test]
fn a_zeno_named_by_its_socket_is_the_only_one_whose_plugins_are_touched() {
    use zeno_harness::{Daemon, built_daemon};
    let files = [("plugin.toml", MANIFEST), ("init.lua", "")];
    let start = || Daemon::start_with_plugins(built_daemon(), &[("scratch", &files)]);
    let (here, there, far) = (start(), start(), start());
    let own = window_over(&here, &here);
    let other = window_over(&there, &far);
    let gone = there.root().join("gone.sock");
    let zeno = |socket: Option<&Path>, words: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeno"));
        if let Some(socket) = socket {
            command.arg("--socket").arg(socket);
        }
        command
            .args(words)
            .env_clear()
            .env("HOME", here.root().join("home"))
            .env("ZENO_SOCKET", &own)
            .env("ZENO_DAEMON_SOCKET", here.socket_path())
            .env("ZENO_PANE", "p1")
            .stdin(Stdio::null());
        let output = command.output().expect("the zeno binary runs");
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code(), said, String::from_utf8_lossy(&output.stderr).into_owned())
    };
    let health = |socket: Option<&Path>| {
        let (code, said, errors) = zeno(socket, &["--json", "plugin", "list"]);
        assert_eq!(code, Some(0), "{errors}");
        let said: serde_json::Value = serde_json::from_str(&said).expect("JSON");
        let plugins = said["plugins"].as_array().expect("a list of plugins").iter();
        plugins
            .map(|plugin| {
                [&plugin["machine"], &plugin["health"]].map(|v| v.as_str().unwrap().into())
            })
            .collect::<Vec<[String; 2]>>()
    };
    let on = |machine: &str, health: &str| [machine.to_string(), health.to_string()];

    let (code, _, errors) = zeno(Some(&other), &["plugin", "disable", "scratch"]);
    assert_eq!(code, Some(0), "{errors}");
    let disabled = [on("this machine", "disabled"), on("devenv", "disabled")];
    assert_eq!(health(Some(&other)), disabled);
    let running = [on("this machine", "running"), on("devenv", "running")];
    assert_eq!(health(None), running, "the pane's own Zeno was changed");

    for words in [
        &["plugin", "list"][..],
        &["plugin", "status", "scratch"],
        &["plugin", "show", "scratch"],
        &["plugin", "logs", "scratch"],
        &["plugin", "disable", "scratch"],
        &["plugin", "enable", "scratch"],
        &["plugin", "forget", "scratch"],
        &["plugin", "stop", "scratch"],
        &["plugin", "stop", "scratch", "--daemon", "laptop"],
    ] {
        let (code, _, errors) = zeno(Some(&gone), words);
        assert_ne!(code, Some(0), "{words:?}");
        assert!(errors.contains("--socket said to look"), "{words:?}: {errors}");
    }
    assert_eq!(health(None), running, "the pane's own Zeno was asked instead");
}

#[test]
fn enable_exits_nonzero_when_one_daemon_cannot_load_the_plugin() {
    use zeno_harness::{Daemon, built_daemon};
    let good = [("plugin.toml", MANIFEST), ("init.lua", "")];
    let broken = [("plugin.toml", MANIFEST), ("init.lua", "error('cannot start this plugin')")];
    let laptop = Daemon::start_with_plugins(built_daemon(), &[("scratch", &good)]);
    let devenv = Daemon::start_with_plugins(built_daemon(), &[("scratch", &broken)]);
    let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["plugin", "enable", "scratch"])
        .env_clear()
        .env("HOME", laptop.root().join("home"))
        .env("ZENO_SOCKET", window_over(&laptop, &devenv))
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(error.contains("devenv") && error.contains("cannot start this plugin"), "{error}");
}

#[test]
fn disk_reload_exits_nonzero_with_the_source_line_of_a_failed_plugin() {
    let daemon = zeno_harness::Daemon::start_with_plugins(zeno_harness::built_daemon(), &[]);
    let config = daemon.zeno_config();
    std::fs::write(config.with_file_name("init.lua"), "error('disk plugin failure')").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["plugin", "reload", "--from-disk"])
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("ZENO_CONFIG", config)
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(error.contains("init.lua:1:") && error.contains("disk plugin failure"), "{error}");
}

/// Runs a command with the plugins beside `config` as the person's own.
fn own(daemon: &zeno_harness::Daemon, config: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(args)
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("ZENO_CONFIG", config)
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .output()
        .unwrap()
}

/// The files reach the daemon as the app sends them, so a module that is left out shows here.
#[test]
fn a_persons_own_pane_type_reaches_the_daemon_with_the_modules_it_requires() {
    let daemon = zeno_harness::Daemon::start_with_plugins(zeno_harness::built_daemon(), &[]);
    let config = daemon.zeno_config();
    let home = config.parent().unwrap();
    for (path, text) in [
        (
            "panes/viewer.lua",
            "return { content = 'shell', args = {
               [require('panes.lib.names').file] = 'string', [require('names').line] = 'int',
             } }",
        ),
        ("panes/lib/names.lua", "return { file = 'from_lib' }"),
        ("names.lua", "return { line = 'from_beside' }"),
    ] {
        std::fs::create_dir_all(home.join(path).parent().unwrap()).unwrap();
        std::fs::write(home.join(path), text).unwrap();
    }
    let run = |args: &[&str]| {
        let output = own(&daemon, &config, args);
        (output.status.success(), format!("{output:?}"))
    };
    let (is_ok, said) = run(&["plugin", "check", home.to_str().unwrap()]);
    assert!(is_ok, "{said}");
    let (is_ok, said) = run(&["plugin", "reload", "--from-disk"]);
    assert!(is_ok, "{said}");
    zeno_harness::until(
        "a pane of the type to be made",
        || {
            let new = ["pane", "new", "--no-window", "--type", "user.viewer"];
            let (is_ok, _) = run(&[&new[..], &["from_lib=a", "from_beside=1"]].concat());
            is_ok
        },
        (),
    );
}

#[test]
fn a_type_is_described_with_what_a_caller_may_leave_out() {
    use serde_json::Value;

    let daemon = zeno_harness::Daemon::start_with_plugins(zeno_harness::built_daemon(), &[]);
    let config = daemon.zeno_config();
    let types = config.with_file_name("panes");
    std::fs::create_dir_all(&types).unwrap();
    let counter = "return { content = 'shell',
        args = { from = { type = 'int', default = 0 }, label = 'string' },
        fields = { count = { type = 'int', default = 0 }, note = 'string' },
        open = function(view, args) view.fields.note = args.label end,
        methods = { add = {
          args = {
            by = { type = 'int', default = 1 }, why = 'string',
            at = { type = 'time', optional = true },
          },
          run = function(view, args) view.fields.count = view.fields.count + args.by end,
        } } }";
    std::fs::write(types.join("counter.lua"), counter).unwrap();
    let run = |args: &[&str]| own(&daemon, &config, args);
    let said = run(&["plugin", "reload", "--from-disk"]);
    assert!(said.status.success(), "{said:?}");
    let pane = zeno_harness::until_some("a pane of the type", || {
        let new = ["pane", "new", "--no-window", "--type", "user.counter", "label=a", "--json"];
        let made = run(&new);
        let made: Value = serde_json::from_slice(&made.stdout).ok()?;
        made["pane"].as_str().map(str::to_string)
    });

    let described = run(&["pane", "describe", &pane]);
    let described = String::from_utf8(described.stdout).unwrap();
    assert!(described.contains("add [at=time] [by=int] why=string"), "{described}");

    let described = run(&["pane", "describe", &pane, "--json"]);
    let described: Value = serde_json::from_slice(&described.stdout).unwrap();
    let required = |params: &Value| -> Vec<(String, bool)> {
        let params = params.as_array().unwrap().iter();
        let required = |param: &Value| param["required"].as_bool().unwrap_or_default();
        params.map(|param| (param["name"].as_str().unwrap().into(), required(param))).collect()
    };
    let named = |name: &str, is_required| (name.to_string(), is_required);
    assert_eq!(required(&described["args"]), [named("from", false), named("label", true)]);
    assert_eq!(required(&described["fields"]), [named("count", false), named("note", true)]);

    let refused = run(&["pane", "call", &pane, "add"]);
    let refused = String::from_utf8(refused.stderr).unwrap();
    assert!(refused.contains("`add` takes [at=time] [by=int] why=string"), "{refused}");
    let called = run(&["pane", "call", &pane, "add", "why=so"]);
    assert!(called.status.success(), "{called:?}");
}

#[test]
fn disk_reload_refuses_an_unclosed_link_pattern_at_its_source_line() {
    use zeno_daemon_proto::{
        Outcome,
        session_request::{Request, SetPlugins},
    };
    use zeno_harness::requests::{expect, session};

    let daemon = zeno_harness::Daemon::start_with_plugins(zeno_harness::built_daemon(), &[]);
    expect(
        &mut daemon.connect(),
        session(Request::SetPlugins(SetPlugins {
            link_rules_generation: "workstation".to_string(),
            ..Default::default()
        })),
        Outcome::Done,
    );
    let config = daemon.zeno_config();
    std::fs::write(config.with_file_name("init.lua"), BROKEN_LINK_RULE).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["plugin", "reload", "--from-disk"])
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("ZENO_CONFIG", config)
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(error.contains("init.lua:2:") && error.contains("link rule `broken`"), "{error}");
    assert!(error.contains("(["), "{error}");
}

#[test]
fn stop_can_target_one_daemon_and_an_untargeted_stop_omits_absent_plugins() {
    use zeno_harness::{Daemon, built_daemon};
    let laptop = Daemon::start_with_plugins(built_daemon(), &[]);
    let devenv = Daemon::start_with_plugins(built_daemon(), &[]);
    let app = window_over(&laptop, &devenv);
    let zeno = |daemon: &Daemon, window: bool, args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeno"));
        command
            .args(args)
            .env_clear()
            .env("HOME", daemon.root().join("home"))
            .env("ZENO_DAEMON_SOCKET", daemon.socket_path());
        if window {
            command.env("ZENO_SOCKET", &app);
        }
        command.output().unwrap()
    };
    let start = |daemon| {
        let started = zeno(
            daemon,
            false,
            &["lua", "--watch", "--detached", "--no-ttl", "--name", "fixture", "-e", "return"],
        );
        assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    };
    start(&laptop);
    start(&devenv);

    let stopped = zeno(&laptop, true, &["plugin", "stop", "fixture", "--daemon", "devenv"]);
    assert!(stopped.status.success(), "{}", String::from_utf8_lossy(&stopped.stderr));
    let miss = zeno(&laptop, true, &["plugin", "stop", "fixture", "--daemon", "devenv"]);
    assert_eq!(miss.status.code(), Some(1));

    let stopped = zeno(&laptop, true, &["--json", "plugin", "stop", "fixture"]);
    assert!(stopped.status.success(), "{}", String::from_utf8_lossy(&stopped.stderr));
    let output: serde_json::Value = serde_json::from_slice(&stopped.stdout).unwrap();
    assert_eq!(output["failed"], serde_json::json!([]));
    assert!(!String::from_utf8_lossy(&stopped.stdout).contains("devenv"));
    let none = zeno(&laptop, true, &["plugin", "stop", "fixture"]);
    assert_eq!(none.status.code(), Some(1));

    start(&devenv);
    let stopped = zeno(&laptop, true, &["plugin", "stop", "fixture"]);
    assert!(stopped.status.success());
    assert!(!String::from_utf8_lossy(&stopped.stdout).contains("no plugin"));
    assert!(stopped.stderr.is_empty());
}

#[test]
#[expect(clippy::too_many_lines, reason = "one SSH link serves both plugin and window assertions")]
fn a_plugin_command_from_ssh_reaches_the_daemons_the_window_holds() {
    use prost::Message;
    use zeno_daemon_proto::{self as daemon_proto, forward_endpoint::Address, forward_request};
    use zeno_harness::requests::{create, expect, in_new_tab, machine_link, make, session};
    use zeno_proto::{OpenWindow, Request, Response, Startup, request::Payload};

    let _turn = zeno::testing::fresh_session();
    let init = r#"
zeno.log.info("from_workstation", {})
zeno.action("where", { title = "Workstation" }, function() return { text = "workstation" } end)
zeno.action("shared", { title = "Shared" }, function() return "workstation" end)
zeno.action("placed", { title = "Placed", run_on = "workstation" },
  function() return "workstation" end)
zeno.every("200ms", function() zeno.log.info("live_workstation", {}) end)
"#;
    let remote_init = r#"
zeno.action("shared", { title = "Shared" }, function() return "devenv" end)
zeno.action("placed", { title = "Placed", run_on = "workstation" },
  function() return "devenv" end)
"#;
    let ssh = zeno_harness::Daemon::start_with_plugins(
        zeno_harness::built_daemon(),
        &[("scratch", &[("plugin.toml", MANIFEST), ("init.lua", remote_init)])],
    );
    std::os::unix::fs::symlink(
        conformance::repo_root().join("crates/zeno-daemon/tests/fixtures/ssh-link"),
        ssh.root().join("ssh"),
    )
    .unwrap();
    let path = format!("{}:/usr/bin:/bin", ssh.root().display());
    let laptop = zeno_harness::Daemon::start_with_plugins_and_environment(
        zeno_harness::built_daemon(),
        &[
            ("scratch", &[("plugin.toml", MANIFEST), ("init.lua", init)]),
            (
                "broken",
                &[
                    ("plugin.toml", "name = \"broken\"\napi = \"0.3\"\n"),
                    ("init.lua", "error('broken on workstation')"),
                ],
            ),
        ],
        &[("PATH", &path)],
    );
    let pane = "far";
    make(&mut ssh.connect(), create(pane, in_new_tab("t")));

    let config = laptop.root().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[[daemon]]\nid = 'laptop'\nsocket = {:?}\n\
             [[daemon]]\nid = 'devenv'\nhost = 'devenv'\nsocket = {:?}\n",
            laptop.socket_path(),
            ssh.socket_path(),
        ),
    )
    .unwrap();
    let command = laptop.root().join("command.sock");
    let dispatch = |payload| {
        let reply = zeno::dispatch(&Request::new(payload).encode_to_vec());
        Response::decode(reply.as_slice()).unwrap()
    };
    zeno::testing::assert_ok(&dispatch(Payload::Startup(Startup {
        config_path: config.display().to_string(),
        command_socket_path: command.display().to_string(),
        ..Startup::default()
    })));
    zeno::testing::assert_ok(&dispatch(Payload::OpenWindow(OpenWindow::default())));
    zeno_harness::until_some("the window to attach the laptop daemon", || {
        match dispatch(Payload::ReadWindow(zeno_proto::ReadWindow::default())).payload {
            Some(zeno_proto::response::Payload::Window(window)) => window
                .daemons
                .into_iter()
                .find(|daemon| daemon.daemon_id == "laptop" && !daemon.socket.is_empty()),
            _ => None,
        }
    });
    let mut coordinator = laptop.connect();
    machine_link(&mut coordinator, "devenv");
    let forward = forward_request::Action::Add(daemon_proto::ForwardSpec {
        machine: "devenv".into(),
        listen: Some(daemon_proto::ForwardEndpoint { address: Some(Address::Port(0)) }),
        target: Some(daemon_proto::ForwardEndpoint { address: Some(Address::Port(3000)) }),
        ..daemon_proto::ForwardSpec::default()
    });
    expect(
        &mut coordinator,
        session(daemon_proto::session_request::Request::Forward(daemon_proto::ForwardRequest {
            action: Some(forward),
        })),
        daemon_proto::Outcome::Done,
    );
    let window = window_over_ssh(&laptop, &ssh, Some((pane, &command)));
    let app = ssh.socket_path().with_file_name("window-daemon-1.sock");
    std::os::unix::fs::symlink(window, &app).unwrap();
    let from_ssh = |args: &[&str]| {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_zeno"));
        cli.args(args)
            .env_clear()
            .env("HOME", ssh.root().join("home"))
            .env("ZENO_SOCKET", &app)
            .env("ZENO_DAEMON_SOCKET", ssh.socket_path())
            .env("ZENO_PANE", pane)
            .stdin(Stdio::null());
        cli
    };
    let run = |args: &[&str]| from_ssh(args).output().unwrap();
    let listed = run(&["plugin", "list"]);
    assert!(listed.status.success(), "{}", String::from_utf8_lossy(&listed.stderr));
    let listed = String::from_utf8_lossy(&listed.stdout);
    assert!(listed.contains("scratch") && listed.contains("running"), "{listed}");

    let shown = run(&["--json", "plugin", "show", "scratch", "--daemon", "laptop"]);
    assert!(shown.status.success(), "{}", String::from_utf8_lossy(&shown.stderr));
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    let plugin = &shown["plugins"][0];
    assert_eq!(plugin["manifest_toml"], MANIFEST);
    assert_eq!(plugin["files"]["init.lua"], init);
    assert!(plugin["registrations"].as_array().unwrap().iter().any(|entry| {
        entry["kind"] == "action" && entry["name"].as_str().unwrap().contains("where")
    }));

    zeno_harness::until(
        "the window to list actions from both daemons",
        || {
            let list = run(&["action", "list"]);
            let catalog = String::from_utf8_lossy(&list.stdout);
            catalog.contains("scratch.where  Workstation  (laptop)")
                && catalog.contains("scratch.shared  Shared  (devenv)")
        },
        (),
    );
    assert_action_routing(&run);
    let logs = run(&["plugin", "logs", "scratch", "--daemon", "laptop"]);
    assert!(logs.status.success(), "{}", String::from_utf8_lossy(&logs.stderr));
    assert!(String::from_utf8_lossy(&logs.stdout).contains("from_workstation"));

    let mut follow = ChildGuard(
        from_ssh(&["plugin", "logs", "scratch", "--daemon", "laptop", "--follow", "--lines", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let live = read_lines_within(follow.0.stdout.take().unwrap(), 1, zeno_harness::PATIENCE);
    assert!(live[0].contains("live_workstation"), "{live:?}");

    let shown = run(&["window"]);
    assert!(shown.status.success(), "{}", String::from_utf8_lossy(&shown.stderr));
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("broken on workstation") && shown.contains("SSH forwards"), "{shown}");
    let shown = run(&["window", "--json"]);
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["forwards"][0]["daemon"], "devenv", "{shown}");

    let disabled = run(&["plugin", "disable", "scratch"]);
    assert!(disabled.status.success(), "{}", String::from_utf8_lossy(&disabled.stderr));
    let status = daemon_cli(&laptop, None, &["plugin", "status", "scratch"]);
    assert!(String::from_utf8_lossy(&status.stdout).contains("disabled"));

    std::fs::remove_file(&app).unwrap();
    let missing_window = ssh.root().join("absent.sock");
    let local = from_ssh(&["plugin", "list"]).env("ZENO_SOCKET", &missing_window).output().unwrap();
    assert!(local.status.success(), "{local:?}");
    let refused = from_ssh(&["action", "run", "scratch.where", "--daemon", "laptop"])
        .env("ZENO_SOCKET", &missing_window)
        .output()
        .unwrap();
    assert!(
        !refused.status.success()
            && String::from_utf8_lossy(&refused.stderr)
                .contains("--daemon laptop needs an open Zeno window"),
        "{refused:?}"
    );
}

fn assert_action_routing(run: &impl Fn(&[&str]) -> std::process::Output) {
    for (args, expected) in [
        (vec!["scratch.where"], "workstation\n"),
        (vec!["scratch.placed"], "workstation\n"),
        (vec!["scratch.shared", "--daemon", "laptop"], "workstation\n"),
        (vec!["scratch.shared", "--daemon", "devenv"], "devenv\n"),
        (vec!["scratch.shared", "--no-window"], "devenv\n"),
    ] {
        let argv: Vec<_> = ["action", "run"].into_iter().chain(args).collect();
        let output = run(&argv);
        assert!(output.status.success(), "{argv:?}: {}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(output.stdout, expected.as_bytes(), "{argv:?}");
    }
    let ambiguous = run(&["action", "run", "scratch.shared"]);
    assert!(!ambiguous.status.success(), "{ambiguous:?}");
    assert!(ambiguous.stdout.is_empty());
    let errors = String::from_utf8_lossy(&ambiguous.stderr);
    assert!(errors.contains("scratch.shared") && errors.contains("devenv, laptop"), "{errors}");
    assert!(errors.contains("--daemon <name>"), "{errors}");
}

/// The socket of a window attached to `laptop`, on this machine and called `laptop` by
/// `--daemon`, and to `devenv`, on the machine `devenv` and called `devenv`.
fn window_over(laptop: &zeno_harness::Daemon, devenv: &zeno_harness::Daemon) -> PathBuf {
    window_over_ssh(laptop, devenv, None)
}

fn window_over_ssh(
    laptop: &zeno_harness::Daemon,
    devenv: &zeno_harness::Daemon,
    ssh: Option<(&str, &Path)>,
) -> PathBuf {
    use prost::Message;
    use zeno_proto::{
        Machine, Response, RosterChanged, RosterPane, RosterTab, Window, frame, response,
    };

    let app = laptop.root().join("app.sock");
    let listener = std::os::unix::net::UnixListener::bind(&app).expect("the test root is writable");
    let socket_seen_from_ssh = |daemon: &zeno_harness::Daemon| {
        let socket = daemon.socket_path();
        if ssh.is_some() {
            socket.with_extension("unreachable").display().to_string()
        } else {
            socket.display().to_string()
        }
    };
    let window = Window {
        name: "window-1".to_string(),
        install: zeno_daemon_proto::install::INSTALL.to_string(),
        daemons: vec![
            Machine {
                socket: socket_seen_from_ssh(laptop),
                daemon_id: "laptop".to_string(),
                ..Machine::default()
            },
            Machine {
                host: "devenv".to_string(),
                socket: socket_seen_from_ssh(devenv),
                daemon_id: "devenv".to_string(),
                ..Machine::default()
            },
        ],
        roster: ssh.map(|(pane, _)| RosterChanged {
            tabs: vec![RosterTab {
                panes: vec![RosterPane {
                    pane_id: pane.to_string(),
                    daemon_id: "devenv".to_string(),
                    ..RosterPane::default()
                }],
                ..RosterTab::default()
            }],
            ..RosterChanged::default()
        }),
        ..Window::default()
    };
    let command = ssh.map(|(_, command)| command.to_path_buf());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Ok(bytes) = frame::read_frame(&mut stream, frame::LARGEST_MESSAGE) else {
                continue;
            };
            if let Some(command) = &command
                && matches!(
                    zeno_proto::Request::decode(bytes.as_slice()).unwrap().payload,
                    Some(
                        zeno_proto::request::Payload::RelayDaemonControl(_)
                            | zeno_proto::request::Payload::ListActions(_)
                    )
                )
            {
                let command = command.clone();
                std::thread::spawn(move || pass_relay(stream, &command, &bytes));
            } else {
                let answer = Response { payload: Some(response::Payload::Window(window.clone())) };
                let _ = frame::write_frame(&mut stream, &answer.encode_to_vec());
            }
        }
    });
    app
}

fn pass_relay(mut cli: std::os::unix::net::UnixStream, command: &Path, request: &[u8]) {
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;

    let mut app = UnixStream::connect(command).unwrap();
    zeno_proto::frame::write_frame(&mut app, request).unwrap();
    let (mut from_app, mut to_cli) = (app.try_clone().unwrap(), cli.try_clone().unwrap());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _ = std::io::copy(&mut from_app, &mut to_cli);
            let _ = to_cli.shutdown(Shutdown::Both);
        });
        let _ = std::io::copy(&mut cli, &mut app);
        let _ = app.shutdown(Shutdown::Both);
    });
}

/// `zeno plugin logs` with `arguments`, in the window `app`: its exit code, stdout and stderr.
fn plugin_logs(
    daemon: &zeno_harness::Daemon,
    app: &Path,
    arguments: &[&str],
) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["plugin", "logs"])
        .args(arguments)
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("ZENO_SOCKET", app)
        .stdin(Stdio::null())
        .output()
        .expect("the zeno binary runs");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// What plugins logged is read from each daemon's own log, for one plugin or every one, at a
/// level or above, from one daemon or all, and followed as it is written.
#[test]
fn logs_reads_what_plugins_logged_from_each_daemons_log() {
    let laptop_init = "zeno.log.info('loaded', { side = 'laptop' })\n\
                       zeno.log.warn('careful', { why = 'two words' })\n\
                       local n = 0\n\
                       zeno.every('200ms', function()\n\
                         n = n + 1\n\
                         zeno.log.info('tick', { n = tostring(n) })\n\
                       end)\n";
    let devenv_init = "zeno.log.info('loaded', { side = 'devenv' })\n";
    let manifest = |name: &str| format!("name = \"{name}\"\nversion = \"1.0.0\"\napi = \"0.3\"\n");
    let (laptop_manifest, devenv_manifest) = (manifest("laptop_side"), manifest("devenv_side"));
    let laptop = zeno_harness::Daemon::start_with_plugins(
        zeno_harness::built_daemon(),
        &[("laptop_side", &[("plugin.toml", &laptop_manifest), ("init.lua", laptop_init)])],
    );
    let devenv = zeno_harness::Daemon::start_with_plugins(
        zeno_harness::built_daemon(),
        &[("devenv_side", &[("plugin.toml", &devenv_manifest), ("init.lua", devenv_init)])],
    );
    let app = window_over(&laptop, &devenv);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let both = loop {
        let (code, out, errors) = plugin_logs(&laptop, &app, &[]);
        if code == 0 && out.contains("side=laptop") && out.contains("side=devenv") {
            break out;
        }
        assert!(std::time::Instant::now() < deadline, "both plugins never logged:\n{out}{errors}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(both.contains("this machine  "), "{both}");
    assert!(both.contains(" info devenv_side loaded side=devenv"), "{both}");
    assert!(both.contains(" warn laptop_side careful why=\"two words\""), "{both}");

    let (code, out, _) = plugin_logs(&laptop, &app, &["laptop_side"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("laptop_side loaded side=laptop") && !out.contains("devenv_side"),
        "{out}"
    );
    assert!(out.contains("No records of `laptop_side` in the log of devenv."), "{out}");

    let (_, out, _) = plugin_logs(&laptop, &app, &["laptop_side", "--level", "warn"]);
    assert!(out.contains("careful") && !out.contains("loaded") && !out.contains("tick"), "{out}");

    let (code, out, _) = plugin_logs(&laptop, &app, &["--daemon", "devenv"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("20") && out.contains("devenv_side loaded"), "unprefixed: {out}");
    assert!(!out.contains("laptop_side"), "{out}");

    let (_, out, _) = plugin_logs(&laptop, &app, &["--json", "devenv_side"]);
    let records: Vec<serde_json::Value> =
        out.lines().map(|line| serde_json::from_str(line).expect("a JSON record")).collect();
    let events: Vec<&str> =
        records.iter().map(|record| record["record"]["event"].as_str().unwrap()).collect();
    assert_eq!(events, ["plugin.devenv_side.loaded", "plugin.loaded"], "the daemon's own too");
    assert_eq!(
        (&records[0]["machine"], &records[0]["record"]["side"]),
        (&"devenv".into(), &"devenv".into())
    );

    let mut following = Command::new(env!("CARGO_BIN_EXE_zeno"))
        .args(["plugin", "logs", "laptop_side", "--follow", "--lines", "1", "--daemon", "laptop"])
        .env_clear()
        .env("HOME", laptop.root().join("home"))
        .env("ZENO_SOCKET", &app)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the zeno binary runs");
    let mut lines =
        std::io::BufRead::lines(std::io::BufReader::new(following.stdout.take().unwrap()));
    let ticks: Vec<String> = lines.by_ref().take(4).map(Result::unwrap).collect();
    let _ = following.kill();
    let _ = following.wait();
    assert!(ticks.iter().all(|line| line.contains(" info laptop_side tick n=")), "{ticks:?}");
    let numbers: Vec<u64> = ticks
        .iter()
        .map(|line| line.rsplit("n=").next().unwrap().parse().expect("a tick's number"))
        .collect();
    let first = numbers[0];
    assert_eq!(numbers, [first, first + 1, first + 2, first + 3], "each tick once, in order");
}

/// Kills and reaps a spawned child even if an assertion panics.
struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Reads `count` lines from `stdout` within `patience`, panicking with what arrived so far rather
/// than wedging if the child stops emitting output.
fn read_lines_within(
    stdout: std::process::ChildStdout,
    count: usize,
    patience: std::time::Duration,
) -> Vec<String> {
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufRead::lines(std::io::BufReader::new(stdout)) {
            let Ok(line) = line else { break };
            if sent.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = std::time::Instant::now() + patience;
    let mut lines = Vec::with_capacity(count);
    while lines.len() < count {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match received.recv_timeout(left) {
            Ok(line) => lines.push(line),
            Err(error) => panic!(
                "expected {count} log lines within {patience:?}, got {} ({error}): {lines:?}",
                lines.len()
            ),
        }
    }
    lines
}

/// When new plugin records arrive between starting `--follow` and reading the log files with
/// `--lines 1`, the older records clipped by `--lines 1` must not replay out of order after the
/// printed history line; `--lines 0` omits history before `--follow` while still delivering live
/// records written after `--follow` subscribed.
#[test]
fn follow_with_lines_limit_never_replays_clipped_records_out_of_order() {
    use zeno_daemon_proto::{self as proto, session_request};
    let init = "local n = 0\n\
                zeno.every('50ms', function()\n\
                  n = n + 1\n\
                  zeno.log.info('tick', { n = tostring(n) })\n\
                end)\n";
    let manifest = "name = \"ticker\"\nversion = \"1.0.0\"\napi = \"0.3\"\n";
    let daemon = zeno_harness::Daemon::start_with_plugins(
        zeno_harness::built_daemon(),
        &[("ticker", &[("plugin.toml", manifest), ("init.lua", init)])],
    );
    let latest_tick = || -> Option<u64> {
        let output = daemon_cli(&daemon, None, &["plugin", "logs", "ticker", "--lines", "1"]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        stdout.lines().last()?.rsplit("n=").next()?.parse().ok()
    };
    let is_read_plugin_log = |request: &proto::Request| {
        matches!(
            &request.service,
            Some(proto::request::Service::Session(proto::SessionRequest {
                request: Some(session_request::Request::ReadPluginLog(_)),
            }))
        )
    };
    let parse_ticks = |ticks: &[String]| -> Vec<u64> {
        ticks
            .iter()
            .map(|line| line.rsplit("n=").next().unwrap().parse().expect("a tick's number"))
            .collect()
    };

    let spawn_follow = |socket: &Path, lines_arg: &str| {
        ChildGuard(
            Command::new(env!("CARGO_BIN_EXE_zeno"))
                .args(["plugin", "logs", "ticker", "--follow", "--lines", lines_arg])
                .env_clear()
                .env("HOME", daemon.root().join("home"))
                .env("ZENO_DAEMON_SOCKET", socket)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .expect("the zeno binary runs"),
        )
    };

    {
        let (relay, gate) = daemon.holding_requests_where(is_read_plugin_log);
        let mut following = spawn_follow(relay.socket_path(), "1");
        zeno_harness::until(
            "ReadPluginLog to be held after FollowLog registered",
            || gate.held() > 0,
            || format!("held={}", gate.held()),
        );
        let at_hold = zeno_harness::until_some("a tick to be logged", latest_tick);
        zeno_harness::until(
            "at least two more ticks to be logged before history reads the file",
            || latest_tick().is_some_and(|n| n >= at_hold + 2),
            || format!("latest={:?}, at_hold={at_hold}", latest_tick()),
        );
        gate.release_all();

        let ticks =
            read_lines_within(following.0.stdout.take().unwrap(), 4, zeno_harness::PATIENCE);
        let numbers = parse_ticks(&ticks);
        let first = numbers[0];
        assert!(first >= at_hold + 2, "expected history past hold ({at_hold} + 2): {numbers:?}");
        assert_eq!(numbers, [first, first + 1, first + 2, first + 3], "each tick once, in order");
    }

    {
        let before_follow = zeno_harness::until_some("a tick before --lines 0 follow", latest_tick);
        let (relay, gate) = daemon.holding_requests_where(is_read_plugin_log);
        let mut zero = spawn_follow(relay.socket_path(), "0");
        zeno_harness::until(
            "ReadPluginLog (--lines 0) to be held",
            || gate.held() > 0,
            || format!("held={}", gate.held()),
        );
        let at_hold = latest_tick().unwrap();
        zeno_harness::until(
            "ticks to arrive while ReadPluginLog (--lines 0) is held",
            || latest_tick().is_some_and(|n| n >= at_hold + 2),
            || format!("latest={:?}, at_hold={at_hold}", latest_tick()),
        );
        gate.release_all();

        let ticks = read_lines_within(zero.0.stdout.take().unwrap(), 3, zeno_harness::PATIENCE);
        let numbers = parse_ticks(&ticks);
        let first = numbers[0];
        assert!(
            first > before_follow,
            "history before --follow ({before_follow}) must not replay for --lines 0: {numbers:?}"
        );
        assert!(
            first <= at_hold + 1,
            "live ticks written after --follow subscribed ({at_hold} + 1) must not be dropped: {numbers:?}"
        );
        assert_eq!(numbers, [first, first + 1, first + 2], "each tick once, in order");
    }
}

fn daemon_cli(
    daemon: &zeno_harness::Daemon,
    pane: Option<&str>,
    arguments: &[&str],
) -> std::process::Output {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_zeno"));
    cli.args(arguments)
        .env_clear()
        .env("HOME", daemon.root().join("home"))
        .env("ZENO_DAEMON_SOCKET", daemon.socket_path())
        .stdin(Stdio::null());
    if let Some(pane) = pane {
        cli.env("ZENO_PANE", pane);
    }
    cli.output().expect("zeno runs")
}

#[test]
fn plugin_show_identifies_which_link_previews_load() {
    use sha2::{Digest, Sha256};
    use zeno_daemon_proto::{
        self as proto,
        session_request::{PluginFile, PushedPlugin, Request, SetPlugins},
    };
    use zeno_harness::requests::{expect, session};

    let init = r#"
zeno.link_rule{ id = "dynamic", pattern = "DYNAMIC", url = "https://example.com",
  preview = function() return { title = "Loaded" } end }
zeno.link_rule{ id = "card", pattern = "CARD", url = "https://example.com",
  preview = { overlay = { at = { role = "terminal.match", side = "above" },
    card = { title = "Static card" } } } }
zeno.link_rule{ id = "line", pattern = "LINE", url = "https://example.com",
  preview = "Static line" }
zeno.link_rule{ id = "plain", pattern = "PLAIN", url = "https://example.com" }
"#;
    let daemon = zeno_harness::Daemon::start_built();
    expect(
        &mut daemon.connect(),
        session(Request::SetPlugins(SetPlugins {
            plugins: vec![PushedPlugin {
                name: "user".into(),
                source: proto::PluginSourceKind::User.into(),
                files: vec![PluginFile {
                    path: "init.lua".into(),
                    content: init.as_bytes().to_vec(),
                    sha256: Sha256::digest(init.as_bytes()).to_vec(),
                }],
                ..Default::default()
            }],
            link_rules_generation: "workstation".into(),
            ..Default::default()
        })),
        proto::Outcome::Done,
    );
    let show = |json| {
        let mut args = vec!["--no-window", "plugin", "show", "user"];
        if json {
            args.insert(0, "--json");
        }
        let output = daemon_cli(&daemon, None, &args);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    let text = show(false);
    for (pattern, suffix) in [
        ("DYNAMIC", " · preview: function"),
        ("CARD", " · preview: fixed"),
        ("LINE", " · preview: fixed"),
        ("PLAIN", ""),
    ] {
        let line = text.lines().find(|line| line.contains(&format!(" · {pattern} → ")));
        assert!(line.is_some_and(|line| line.ends_with(&format!("example.com{suffix}"))), "{text}");
    }
    let description: serde_json::Value = serde_json::from_str(&show(true)).unwrap();
    let rules = description["plugins"][0]["link_rules"].as_array().unwrap();
    let read = |id| rules.iter().find(|rule| rule["id"] == id).unwrap();
    assert_eq!(read("dynamic")["preview_kind"], "function");
    assert_eq!(read("card")["preview_kind"], "fixed");
    assert_eq!(read("line")["preview_kind"], "fixed");
    assert_eq!(read("line")["preview"], "Static line");
    assert_eq!(read("plain").get("preview_kind"), Some(&serde_json::Value::Null));
}

#[test]
fn a_declared_verb_runs_and_its_help_survives_an_offline_daemon() {
    use zeno_daemon_proto::{self as proto, session_request};
    use zeno_harness::requests::{expect, session};

    let files = [
        ("plugin.toml", MANIFEST),
        (
            "init.lua",
            r#"
zeno.command("sample", {
  summary = "A test command's summary",
  flags = {
    word = { type = "string", required = true },
    mode = { type = "enum", values = { "choice with 'quotes' and parentheses()" } },
  },
  run = function(ctx) return {
    text = ctx.flags.word, json = { word = ctx.flags.word, json = ctx.json }
  } end,
  subcommands = {
    read = { args = { { name = "item", type = "string" } }, run = function() return "read" end },
  },
})
zeno.command("gather", {
  flags = { from = { type = "string", repeatable = true }, loud = { type = "bool", repeatable = true } },
  args = { { name = "argv", type = "string", variadic = true } },
  run = function(ctx)
    return { json = { from = ctx.flags.from, loud = #ctx.flags.loud, argv = ctx.args.argv } }
  end,
})
zeno.command("window", { run = function() return "SHADOWED" end })
"#,
        ),
    ];
    let mut daemon = zeno_harness::Daemon::start_with_plugins(
        zeno_harness::built_daemon(),
        &[("scratch", &files)],
    );
    let said = daemon_cli(&daemon, None, &["sample", "--word", "a single argument"]);
    assert!(said.status.success(), "{said:?}");
    assert_eq!(said.stdout, b"a single argument\n");
    let said = daemon_cli(&daemon, None, &["sample", "--word", "second value", "--json"]);
    assert!(said.status.success(), "{said:?}");
    let doc: serde_json::Value = serde_json::from_slice(&said.stdout).unwrap();
    assert_eq!(doc, serde_json::json!({ "word": "second value", "json": true }));

    let literal_help = daemon_cli(&daemon, None, &["sample", "--word", "--help", "--json"]);
    assert!(literal_help.status.success(), "{literal_help:?}");
    let doc: serde_json::Value = serde_json::from_slice(&literal_help.stdout).unwrap();
    assert_eq!(doc, serde_json::json!({ "word": "--help", "json": true }));

    let gathered = daemon_cli(
        &daemon,
        None,
        &["gather", "--json", "--from=a", "--loud", "--from", "b", "--", "make", "-h", "--json"],
    );
    assert!(gathered.status.success(), "{gathered:?}");
    let doc: serde_json::Value = serde_json::from_slice(&gathered.stdout).unwrap();
    assert_eq!(
        doc,
        serde_json::json!({ "from": ["a", "b"], "loud": 1, "argv": ["make", "-h", "--json"] })
    );

    let listing = daemon_cli(&daemon, None, &["plugin", "status", "scratch"]);
    let listing = String::from_utf8_lossy(&listing.stdout);
    assert!(listing.contains("shadowed command: window"), "{listing}");
    let completion = daemon_cli(&daemon, None, &["completions", "zsh"]);
    assert!(completion.status.success(), "{completion:?}");
    let completion = String::from_utf8_lossy(&completion.stdout);
    assert!(completion.contains("sample"), "{completion}");
    assert!(completion.contains("--mode"), "{completion}");
    assert!(completion.contains("'*--from="), "offered again once given: {completion}");
    assert!(completion.contains("'*--loud["), "offered again once given: {completion}");
    assert!(completion.contains("'*::_plugin-positional-0"), "{completion}");
    assert!(completion.contains("_plugin-positional-0:_default"), "{completion}");
    assert!(!completion.contains("A test command's summary"));
    assert!(!completion.contains("choice with 'quotes' and parentheses()"));
    let core = daemon_cli(&daemon, None, &["window", "--no-window"]);
    assert!(core.status.success(), "{core:?}");
    assert!(!String::from_utf8_lossy(&core.stdout).contains("SHADOWED"));

    expect(
        &mut daemon.connect(),
        session(session_request::Request::Stop(session_request::Stop {})),
        proto::Outcome::Done,
    );
    daemon.wait_for_exit();
    let help = daemon_cli(&daemon, None, &["sample", "--help"]);
    assert!(help.status.success(), "{help:?}");
    assert!(String::from_utf8_lossy(&help.stdout).contains("--word"));
    assert!(String::from_utf8_lossy(&help.stderr).contains("may be stale"));
    let help = daemon_cli(&daemon, None, &["gather", "--help"]);
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("[argv]...") && help.contains("[repeatable]"), "{help}");
    let root = daemon_cli(&daemon, None, &["--help"]);
    assert!(String::from_utf8_lossy(&root.stdout).contains("Plugin commands (cached)"));
}
