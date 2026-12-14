//! The harness `muster docs adapters` builds, Sprocket, run as the guide says to run it.
//!
//! Every file is read out of the guide itself, from the indented block after a line ending in
//! its path, and every answer the guide shows is compared with what this Muster prints, so the
//! guide cannot drift from what works. Sprocket needs Python 3 and nothing from any vendor.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use muster_daemon_proto as proto;
use muster_harness::requests::{create, in_new_tab, make, screen_text, snapshot, until_text};
use muster_harness::{Daemon, until};

const GUIDE: &str = include_str!("../../../../docs/cli/adapters.md");

/// The guide's lines, its code blocks' four spaces of indent kept.
fn lines() -> Vec<&'static str> {
    GUIDE.lines().collect()
}

/// The indented block starting at or after `from`: its lines unindented, up to the next line of
/// prose, with blank lines inside it kept and those after it dropped.
fn block_at(lines: &[&str], from: usize) -> (String, usize) {
    let start = (from..lines.len())
        .find(|&at| lines[at].starts_with("    "))
        .expect("an indented block follows");
    let mut end = start;
    while end < lines.len() && (lines[end].starts_with("    ") || lines[end].is_empty()) {
        end += 1;
    }
    while lines[end - 1].is_empty() {
        end -= 1;
    }
    let text: Vec<&str> =
        lines[start..end].iter().map(|line| line.get(4..).unwrap_or("")).collect();
    (text.join("\n") + "\n", end)
}

/// Every file the guide writes, by its path under the home: each a line ending in the path, in
/// backquotes and starting `~/`, and a colon, before the block holding it.
fn files() -> Vec<(String, String)> {
    let lines = lines();
    let mut found = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let Some(head) = line.strip_suffix("`:") else { continue };
        let Some((_, path)) = head.rsplit_once('`') else { continue };
        let Some(path) = path.strip_prefix("~/") else { continue };
        found.push((path.to_string(), block_at(&lines, at + 1).0));
    }
    found
}

/// What the guide shows `command` printing: the block after the prose that follows the line
/// running it.
fn answer_to(command: &str) -> String {
    let lines = lines();
    let ran = lines
        .iter()
        .position(|line| line.strip_prefix("    ") == Some(command))
        .unwrap_or_else(|| panic!("the guide runs `{command}`"));
    let (_, end) = block_at(&lines, ran);
    block_at(&lines, end).0
}

/// The program, and the hook it runs before its first prompt, by their paths in `files`.
const PROGRAM: &str = "bin/sprocket";
const HOOK: &str = ".muster/harnesses/sprocket/hooks/muster";

/// An executable file holding `text`, the same one on every run. macOS checks a new executable the
/// first time it runs, one at a time for the whole machine, so on a busy machine a file written
/// afresh can take longer to start than a test waits. Keep it beside the test roots so a helper
/// can be hard-linked even when the build directory is on another volume.
fn kept(home: &Path, text: &str) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    let root = home.parent().and_then(Path::parent).expect("the home sits under a test root");
    let directory = root.join("adapter-guide");
    let file = directory.join(format!("{:016x}", hasher.finish()));
    if !file.exists() {
        std::fs::create_dir_all(&directory).unwrap();
        // Renamed into place, so that a run beside this one never starts half of it.
        let partial = file.with_extension(std::process::id().to_string());
        std::fs::write(&partial, text).unwrap();
        make_executable(&partial);
        std::fs::rename(&partial, &file).unwrap();
    }
    file
}

fn make_executable(file: &Path) {
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Sprocket's directories written into a daemon's home, as the guide has them, with the files its
/// `chmod` names made executable.
struct Guide {
    daemon: Daemon,
}

impl Guide {
    fn laid_out() -> Guide {
        let files = files();
        let daemon = Daemon::start_with_home(&|home| {
            for (path, text) in &files {
                let file = home.join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                if path == PROGRAM {
                    std::os::unix::fs::symlink(kept(home, text), &file).unwrap();
                    continue;
                }
                if path.contains("sprocket/helpers/") {
                    muster_harness::link_or_copy_executable(&kept(home, text), &file);
                    continue;
                }
                std::fs::write(&file, text).unwrap();
                if path.contains("sprocket/hooks/") {
                    make_executable(&file);
                }
            }
        });
        Guide { daemon }
    }

    fn home(&self) -> PathBuf {
        self.daemon.root().join("home")
    }

    /// The real `muster` outside every pane, as the person following the guide, with no window
    /// to answer: the daemon does.
    fn muster(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_muster"))
            .args(arguments)
            .env_clear()
            .env("HOME", self.home())
            .env("PATH", "/usr/bin:/bin")
            .env("MUSTER_SOCKET", self.daemon.root().join("no-window.sock"))
            .env("MUSTER_DAEMON_SOCKET", self.daemon.socket_path())
            .stdin(Stdio::null())
            .output()
            .expect("the muster binary runs")
    }

    /// `output`'s stdout, which must have succeeded, as the guide would show it: the home as
    /// `~`, and the detection engine's version as whatever the guide's says.
    fn shown(&self, output: &Output) -> String {
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
        let home = self.home().display().to_string();
        as_shown(&String::from_utf8_lossy(&output.stdout).replace(&home, "~"))
    }
}

/// `text` with the numbers that differ from one run or one Muster to the next read as N: the
/// detection engine's version, which the guide states as it was written, and a process id.
fn as_shown(text: &str) -> String {
    let mut shown = text.to_string();
    for before in ["detection engine ", "found as process "] {
        let mut rest = shown.as_str();
        let mut out = String::new();
        while let Some(at) = rest.find(before) {
            let after = at + before.len();
            out.push_str(&rest[..after]);
            rest = rest[after..].trim_start_matches(|c: char| c.is_ascii_digit());
            out.push('N');
        }
        shown = out + rest;
    }
    shown
}

#[test]
fn the_guide_s_harness_is_checked_installed_and_detected_as_it_says() {
    let guide = Guide::laid_out();

    let directory = guide.home().join(".muster/harnesses/sprocket");
    let checked = guide.muster(&["harness", "check", &directory.display().to_string()]);
    assert_eq!(
        guide.shown(&checked),
        as_shown(&answer_to("muster harness check ~/.muster/harnesses/sprocket"))
    );

    let installed = guide.muster(&["harness", "install", "sprocket"]);
    assert_eq!(guide.shown(&installed), answer_to("muster harness install sprocket"));
    let hook = guide.home().join(".sprocket/hooks/muster");
    let copied = std::fs::read_to_string(&hook).expect("the hook was copied");
    assert_eq!(Some(&copied), files().iter().find(|(path, _)| path == HOOK).map(|(_, text)| text));
    let mode = hook.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o111, 0o111, "the copied hook can be run");
    std::fs::remove_file(&hook).unwrap();
    std::os::unix::fs::symlink(kept(&guide.home(), &copied), &hook).unwrap();

    let mut control = guide.daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    until_text(&mut control, "p1", "$");
    guide.daemon.type_into("p1", "~/bin/sprocket");
    until_text(&mut control, "p1", "sprocket>");
    let state = |control: &mut muster_harness::Control| {
        snapshot(control)
            .panes
            .into_iter()
            .find(|pane| pane.pane == "p1")
            .map(|pane| (pane.harness.clone(), pane.agent_state()))
    };
    let mut wanted = |want: proto::AgentState| {
        until(
            &format!("p1 to read sprocket {want:?}"),
            || state(&mut control) == Some((Some("sprocket".to_string()), want)),
            || {
                let read = state(&mut guide.daemon.connect());
                let screen = screen_text(&mut guide.daemon.connect(), "p1");
                let processes = muster_harness::descendant_process_states();
                format!("it reads {read:?}, and shows:\n{screen}\nrunning:\n{processes}")
            },
        );
    };
    wanted(proto::AgentState::Idle);
    guide.daemon.type_into("p1", "hello");
    wanted(proto::AgentState::Working);
    wanted(proto::AgentState::Idle);

    let detected = guide.shown(&guide.muster(&["pane", "detect", "--pane", "p1"]));
    let guide_s = as_shown(&answer_to("muster pane detect --pane otter")).replace("otter", "p1");
    assert_eq!(detected, guide_s);

    // Ctrl-D, since one killed with its pane leaves its socket behind.
    guide.daemon.type_into("p1", "\u{4}");
    until(
        "Sprocket to end",
        || state(&mut control).is_some_and(|(harness, _)| harness.is_none()),
        || screen_text(&mut guide.daemon.connect(), "p1"),
    );
}

/// A message written to Sprocket's socket in the form its `[wake_socket]` declares is printed, so the
/// declaration and the program agree.
#[test]
fn the_guide_s_wake_socket_declaration_reaches_its_program() {
    let root = std::env::temp_dir().join(format!("muster-adapter-guide-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let program = root.join("sprocket");
    let files = files();
    let text = |wanted: &str| {
        files.iter().find(|(path, _)| path == wanted).map(|(_, text)| text.clone()).unwrap()
    };
    std::fs::write(&program, text(PROGRAM)).unwrap();
    let adapter: toml::Value =
        toml::from_str(&text(".muster/harnesses/sprocket/adapter.toml")).unwrap();
    let wake = adapter["wake_socket"]["wake"].as_str().unwrap();

    let mut sprocket = Ended(
        // Started with a file at its socket's path, as a killed Sprocket leaves one for the next
        // to be given its process id.
        Command::new("sh")
            .args(["-c", "touch /tmp/sprocket-$$.sock; exec python3 \"$0\" 2>&1"])
            .arg(&program)
            .env("SPROCKET_HOME", root.join("no-hooks"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("sh runs"),
    );
    let printed = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let out = BufReader::new(sprocket.0.stdout.take().unwrap());
    let reading = printed.clone();
    std::thread::spawn(move || {
        for line in out.lines().map_while(Result::ok) {
            let mut printed = reading.lock().unwrap();
            printed.push_str(&line);
            printed.push('\n');
        }
    });
    let socket = PathBuf::from(format!("/tmp/sprocket-{}.sock", sprocket.0.id()));
    let mut connection = None;
    until(
        "Sprocket to listen on its wake socket",
        || {
            connection = std::os::unix::net::UnixStream::connect(&socket).ok();
            connection.is_some()
        },
        || {
            let ended = sprocket.0.try_wait();
            format!("Sprocket has ended: {ended:?}. It printed: {}", printed.lock().unwrap())
        },
    );
    let message = "hello from the guide's test";
    let line = wake.replace("{text:json}", &serde_json::to_string(message).unwrap());
    let mut connection = connection.unwrap();
    writeln!(connection, "{line}").unwrap();
    drop(connection);

    let wanted = format!("[message] {message}");
    until(
        "Sprocket to print the message its wake socket was sent",
        || printed.lock().unwrap().contains(&wanted),
        || format!("Sprocket printed: {}", printed.lock().unwrap()),
    );
    drop(sprocket.0.stdin.take());
    until("Sprocket to end with its input", || sprocket.0.try_wait().unwrap().is_some(), ());
    assert!(!socket.exists(), "Sprocket takes its socket away");
    let _ = std::fs::remove_dir_all(&root);
}

/// A child killed when the test is done with it, a failing assertion included.
struct Ended(std::process::Child);

impl Drop for Ended {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Every word the guide writes as code: in backquotes, in an indented block or in a fenced one.
fn code_words() -> std::collections::HashSet<String> {
    let mut code = Vec::new();
    let mut fenced = false;
    for line in GUIDE.lines() {
        if line.starts_with("```") {
            fenced = !fenced;
        } else if fenced || line.starts_with("    ") {
            code.push(line.to_string());
        } else {
            code.extend(line.split('`').skip(1).step_by(2).map(str::to_string));
        }
    }
    code.iter()
        .flat_map(|code| code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')))
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// The names serde lists after "expected" when `refused` was refused for an unknown key.
fn expected_keys(refused: Result<impl std::fmt::Debug, String>) -> Vec<String> {
    let said = refused.expect_err("an unknown key is refused");
    let (_, expected) = said.split_once("expected").expect("serde lists the keys it knows");
    expected.split('`').skip(1).step_by(2).map(str::to_string).collect()
}

/// A key a manifest, a capture, a shipped `adapter.toml` or `report` takes that the guide never
/// names is one a harness author cannot find, so each is held to appearing in it.
#[test]
fn the_guide_names_every_key_and_flag_an_adapter_can_use() {
    use muster_detect::{Capture, Manifest};
    let manifest = |text: &str| expected_keys(Manifest::parse(&format!("id = \"x\"\n{text}")));
    let regions = "min_engine_version = 21\n";
    let mut keys = [
        manifest("zzz = 1"),
        manifest("[[rules]]\nid = \"r\"\nzzz = 1"),
        manifest("[session]\nzzz = 1"),
        manifest("[server]\nzzz = 1"),
        manifest(&format!("{regions}[[rows]]\nid = \"r\"\nregex = 'a'\nzzz = 1")),
        manifest(&format!("{regions}[regions.a]\nzzz = 1")),
        manifest(&format!("{regions}[regions.a]\nstart = {{ row = \"r\", zzz = 1 }}")),
        expected_keys(Capture::parse(r#"{"screen": "", "zzz": 1}"#)),
        expected_keys(Capture::parse(r#"{"screen": "", "foreground": {"zzz": 1}}"#)),
        expected_keys(Capture::parse(
            r#"{"screen": "", "foreground": {"shell": 1, "group": 1, "processes": [{"zzz": 1}]}}"#,
        )),
    ]
    .concat();

    let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extras/harnesses");
    for harness in std::fs::read_dir(shipped).unwrap() {
        let Ok(text) = std::fs::read_to_string(harness.unwrap().path().join("adapter.toml")) else {
            continue;
        };
        let adapter: toml::Table = toml::from_str(&text).unwrap();
        for (key, value) in adapter {
            if let toml::Value::Table(table) = &value {
                keys.extend(table.keys().cloned());
            }
            keys.push(key);
        }
    }

    let usage = Command::new(muster_harness::built_daemon())
        .args(["report", "--help"])
        .output()
        .expect("muster-daemon runs");
    let usage = String::from_utf8_lossy(&usage.stdout);
    let synopsis = usage.split("\n\n").next().unwrap();
    keys.extend(
        synopsis
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .filter(|word| word.starts_with("--"))
            .map(str::to_string),
    );

    for sample in ["if_missing", "foreground", "wake_socket", "--from-sum"] {
        assert!(keys.iter().any(|key| key == sample), "{sample} was not gathered: {keys:?}");
    }
    let named = code_words();
    let missing: std::collections::BTreeSet<&String> =
        keys.iter().filter(|key| !named.contains(*key)).collect();
    assert!(missing.is_empty(), "`muster docs adapters` never names {missing:?}");
}
