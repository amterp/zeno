//! `zeno pane detect` and `zeno pane capture`: what detection makes of a screen, live or
//! saved, and the loop a person writing a manifest for a TUI Zeno has never seen runs - capture
//! its screens, then replay the folder against the manifest in a shell script with no Zeno
//! running.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use zeno_harness::requests::{create, in_new_tab, make};
use zeno_harness::{Daemon, fake_agent_manifest};

/// A TUI no built-in manifest knows: `tally` counts, then waits at a `> ` prompt.
const TALLY: &str = r#"
id = "tally"
min_engine_version = 5

[[rules]]
id = "counting"
state = "working"
region = "bottom_non_empty_lines(2)"
contains = ["counting"]

[[rules]]
id = "ready"
state = "idle"
priority = 1
region = "bottom_non_empty_lines(1)"
line_regex = ['^> ']
prompt = '^> '
"#;

/// A scratch directory of the test's own, gone with it.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Scratch {
        let path =
            std::env::temp_dir().join(format!("zeno-cli-detect-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("screens")).unwrap();
        std::fs::create_dir_all(path.join("home")).unwrap();
        Scratch(path)
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    /// The real binary, with nothing of the developer's own Zeno in its environment.
    fn zeno(&self, arguments: &[&str], daemon: Option<&Daemon>) -> Output {
        self.zeno_from(&self.0, arguments, daemon)
    }

    fn zeno_from(&self, from: &Path, arguments: &[&str], daemon: Option<&Daemon>) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeno"));
        command
            .args(arguments)
            .current_dir(from)
            .env_clear()
            .env("HOME", self.0.join("home"))
            .env("ZENO_HOME", self.0.join("home/.zeno"))
            .env("ZENO_SOCKET", self.0.join("no-window.sock"))
            .stdin(Stdio::null());
        if let Some(daemon) = daemon {
            command.env("ZENO_DAEMON_SOCKET", daemon.socket_path());
        }
        command.output().expect("the zeno binary runs")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[track_caller]
fn ok(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[track_caller]
fn json_of(output: &Output) -> Value {
    serde_json::from_str(&ok(output)).expect("an answer in JSON")
}

#[test]
fn a_folder_of_saved_screens_is_replayed_against_a_manifest_with_no_zeno_running() {
    let scratch = Scratch::new("replay");
    let manifest = scratch.write("tally.toml", TALLY);
    scratch.write("screens/counting.json", r#"{"screen": "tally\ncounting 3 of 9"}"#);
    scratch.write("screens/ready.json", r#"{"screen": "tally\n> ", "title": "tally"}"#);
    scratch.write(
        "screens/draft.json",
        r#"{"screen": "tally\n> half typed\n", "typed": "tally\n> half typed"}"#,
    );

    let mut read = Vec::new();
    let mut screens: Vec<PathBuf> = std::fs::read_dir(scratch.0.join("screens"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    screens.sort();
    for screen in &screens {
        let answer = json_of(&scratch.zeno(
            &[
                "pane",
                "detect",
                "--screen",
                screen.to_str().unwrap(),
                "--manifest",
                manifest.to_str().unwrap(),
                "--json",
            ],
            None,
        ));
        read.push((
            screen.file_stem().unwrap().to_string_lossy().into_owned(),
            answer["state"].as_str().unwrap().to_string(),
            answer["rule"].as_str().unwrap_or_default().to_string(),
            answer["prompt"]["holds"].as_str().map(str::to_string),
        ));
        let decided: Vec<&Value> = answer["rules"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|rule| rule["decided"] == true)
            .collect();
        assert!(decided.len() <= 1, "{answer}");
        assert_eq!(answer["identifies"], false, "a saved screen with no foreground names none");
    }
    let expected = |name: &str, state: &str, rule: &str, holds: Option<&str>| {
        (name.to_string(), state.to_string(), rule.to_string(), holds.map(str::to_string))
    };
    assert_eq!(
        read,
        [
            expected("counting", "working", "counting", None),
            expected("draft", "idle", "ready", Some("half typed")),
            expected("ready", "idle", "ready", Some("")),
        ]
    );

    // Read by a person: which rule fired, on what text.
    let said = ok(&scratch.zeno(
        &[
            "pane",
            "detect",
            "--screen",
            scratch.0.join("screens/ready.json").to_str().unwrap(),
            "--manifest",
            manifest.to_str().unwrap(),
        ],
        None,
    ));
    assert!(said.contains("idle, by rule ready"), "{said}");
    assert!(said.contains("✓ ready"), "{said}");
    assert!(said.contains("← decided"), "{said}");
    assert!(said.contains("✗ counting"), "{said}");
    assert!(said.contains("│> "), "the region's text: {said}");
}

#[test]
fn a_saved_screen_names_each_row_that_contributed_to_a_draft() {
    let scratch = Scratch::new("draft-rows");
    let manifest = scratch
        .write("codex.toml", include_str!("../../../../extras/harnesses/codex/manifest.toml"));
    let screen = scratch.write(
        "draft.json",
        r#"{"agent":"codex","screen":"• Work is done.\n\n› first line\n\n  second line\n\n  ← for agents · ? for shortcuts\n"}"#,
    );
    let said = ok(&scratch.zeno(
        &[
            "pane",
            "detect",
            "--screen",
            screen.to_str().unwrap(),
            "--manifest",
            manifest.to_str().unwrap(),
        ],
        None,
    ));
    assert!(said.contains("holds \"first line second line\""), "{said}");
    assert!(said.contains("  draft rows 3, 5"), "{said}");
}

#[test]
fn a_manifest_that_cannot_be_used_says_why() {
    let scratch = Scratch::new("broken");
    let screen = scratch.write("screen.json", r#"{"screen": "tally\n"}"#);
    let broken =
        scratch.write("tally.toml", "id = \"tally\"\n[[rules]]\nid = 'x'\nregion = 'nowhere'\n");
    let output = scratch.zeno(
        &[
            "pane",
            "detect",
            "--screen",
            screen.to_str().unwrap(),
            "--manifest",
            broken.to_str().unwrap(),
        ],
        None,
    );
    assert_ne!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("is not a manifest Zeno can use"), "{stderr}");
    assert!(stderr.contains("nowhere"), "the parser's own reason: {stderr}");

    let unknown = scratch.write("unknown.json", r#"{"screen": "", "colour": "red"}"#);
    let output = scratch.zeno(&["pane", "detect", "--screen", unknown.to_str().unwrap()], None);
    assert_ne!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("colour"), "{stderr}");
}

#[test]
fn a_harness_directory_s_manifest_is_read_by_the_directory_s_name() {
    let scratch = Scratch::new("directory");
    let screen = scratch.write(
        "screen.json",
        r#"{"screen": "tally\n> ", "foreground": {"shell": 1, "group": 2, "processes": [{"pid": 2, "name": "abacus"}]}}"#,
    );
    let draft = TALLY.replace("id = \"tally\"", "id = \"tally\"\naliases = [\"abacus\"]");
    for directory in ["tally", "elsewhere", "home/.zeno/agent-detection"] {
        std::fs::create_dir_all(scratch.0.join(directory)).unwrap();
    }
    let manifest = scratch.write("tally/manifest.toml", &draft);
    // In use already under the same id, and knowing nothing of the alias.
    scratch.write("home/.zeno/agent-detection/tally.toml", TALLY);
    let detect = |manifest: &str, from: &str| {
        let screen = screen.to_str().unwrap();
        let arguments = ["pane", "detect", "--screen", screen, "--manifest", manifest, "--json"];
        scratch.zeno_from(&scratch.0.join(from), &arguments, None)
    };

    for (named, from) in [
        (manifest.to_str().unwrap(), "."),
        ("manifest.toml", "tally"),
        ("../manifest.toml", "tally/inside"),
    ] {
        std::fs::create_dir_all(scratch.0.join(from)).unwrap();
        let answer = json_of(&detect(named, from));
        assert_eq!(answer["rule"], "ready", "{named}: {answer}");
        assert_eq!(answer["identifies"], true, "{named} in place of the one in use: {answer}");
    }

    let misnamed = scratch.write("elsewhere/manifest.toml", &draft);
    let output = detect(misnamed.to_str().unwrap(), ".");
    assert_ne!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the directory is named for a different agent"), "{stderr}");
}

#[test]
fn a_captured_pane_replays_offline_as_it_reads_live() {
    let scratch = Scratch::new("live");
    let daemon = Daemon::start_detecting();
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.until_agent("p1", zeno_daemon_proto::AgentState::Idle);

    let live = json_of(
        &scratch.zeno(&["--no-window", "pane", "detect", "--pane", "p1", "--json"], Some(&daemon)),
    );
    assert_eq!(live["agent"], "claude", "{live}");
    assert_eq!(live["published"]["agent"], "claude", "{live}");
    assert_eq!(live["state"], "idle", "{live}");
    assert!(live["process"]["pid"].is_u64(), "{live}");

    let saved = scratch.0.join("screens/p1.json");
    let said = ok(&scratch.zeno(
        &["--no-window", "pane", "capture", "--pane", "p1", saved.to_str().unwrap()],
        Some(&daemon),
    ));
    assert!(said.contains("captured p1 to"), "{said}");
    let mode = std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "a screen can hold a secret");

    // Over a file anyone could read, the capture is still the owner's alone; and a capture that
    // cannot be written leaves the file it would have replaced.
    let earlier = scratch.write("screens/earlier.json", "{}");
    std::fs::set_permissions(&earlier, std::fs::Permissions::from_mode(0o644)).unwrap();
    ok(&scratch.zeno(
        &["--no-window", "pane", "capture", "--pane", "p1", earlier.to_str().unwrap()],
        Some(&daemon),
    ));
    let mode = std::fs::metadata(&earlier).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let screens = scratch.0.join("screens");
    std::fs::set_permissions(&screens, std::fs::Permissions::from_mode(0o500)).unwrap();
    let refused = scratch.zeno(
        &["--no-window", "pane", "capture", "--pane", "p1", earlier.to_str().unwrap()],
        Some(&daemon),
    );
    std::fs::set_permissions(&screens, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_ne!(refused.status.code(), Some(0));
    assert!(written_is_json(&earlier), "the earlier capture is whole");

    // Replayed with the manifest the daemon judged by, saved where the daemon would read it.
    let manifest = scratch.write("claude.toml", &fake_agent_manifest("claude"));
    let replayed = json_of(&scratch.zeno(
        &[
            "pane",
            "detect",
            "--screen",
            saved.to_str().unwrap(),
            "--manifest",
            manifest.to_str().unwrap(),
            "--json",
        ],
        None,
    ));
    for key in ["state", "rule", "prompt", "agent"] {
        assert_eq!(replayed[key], live[key], "{key}: live {live} replayed {replayed}");
    }
    assert_eq!(replayed["identifies"], true, "the recorded foreground is the fake agent");

    let printed =
        ok(&scratch.zeno(&["--no-window", "pane", "capture", "--pane", "p1", "-"], Some(&daemon)));
    let printed: Value = serde_json::from_str(&printed).expect("the capture, printed");
    assert!(printed["screen"].as_str().unwrap().contains("PROBE-STATE:IDLE"), "{printed}");
    assert!(written_is_json(&saved));
}

fn written_is_json(path: &Path) -> bool {
    serde_json::from_str::<Value>(&std::fs::read_to_string(path).unwrap()).is_ok()
}
