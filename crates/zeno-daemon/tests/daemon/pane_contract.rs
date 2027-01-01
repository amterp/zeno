//! One file browser in three languages, held to one recording: what the browser that Zeno ships, which
//! is in Lua, has on screen, in its fields and among its events after each step. The one in Rust is
//! this test binary, and the one in Go is `extras/pane-type-go`, which is tested where Go is installed.
//!
//! After a change to `plugins/files`, record it again and read the diff:
//! `ZENO_RECORD_CONTRACT=1 cargo test -p zeno-daemon --test daemon -- pane_contract::the_shipped`.

mod browser_program;

use std::cell::RefCell;
use std::fs::File;
use std::os::fd::FromRawFd as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use api::answer::Detail;
use api::pane_request::Request as Pane;
use conformance::{CaseError, Conformance, repo_root};
use proto::pane_request::Create;
use serde_json::{Value, json};
use zeno_core::input::Key;
use zeno_harness::{Input, PATIENCE, write_script};

use crate::api_linked::identity;
use crate::core_actions::app;
use crate::lua_types::press_in_rows;
use crate::own_plugins::FILES;
use crate::pane_calls::{call, called};
use crate::persistence::record;
use crate::pushed_plugins::{file, init_lua, pushed};
use crate::support::*;
use crate::workspace::{configure, put};

const BROWSER_TOML: &str = include_str!("../../../../extras/pane-type-go/browser.toml");
const RECORDS: &str = "ZENO_RECORD_CONTRACT";
/// Set for the test binary when it is to be the program of a pane.
const IS_PROGRAM: &str = "ZENO_TEST_BROWSER_PROGRAM";
const PANE: &str = "browser";

/// A browser of a directory with a few files, and what it told of so far.
struct Browser {
    daemon: Daemon,
    control: Control,
    _app: Control,
    input: Input,
    client: Api,
    root: PathBuf,
    /// The revision to ask for events after.
    seen: Option<String>,
    steps: usize,
}

impl Browser {
    /// Opens `pane_type` once `provides` has given the daemon the plugin with it.
    fn opened(pane_type: &str, provides: impl FnOnce(&Daemon, &mut Control)) -> Browser {
        let binary = env!("CARGO_BIN_EXE_zeno-daemon");
        let daemon = Daemon::start_with_plugins(binary, &[("files", FILES)]);
        let root = daemon.root().canonicalize().unwrap().join("shop");
        for (name, text) in
            [("a.txt", "first\nsecond\n"), ("b.txt", "other\n"), ("src/main.rs", "fn main() {}\n")]
        {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let mut control = daemon.connect();
        provides(&daemon, &mut control);
        // A pane opens beside another only in a window that the daemon knows of.
        configure(&mut control);
        put(&mut control, "window-1", &["t1"]);
        // Zeno looks for changes in a directory only while a window shows the pane.
        let window = app(&daemon, true);
        let root_file = json!({ "daemon": identity(&daemon), "machine": "", "path": root });
        let request = create_request(Create {
            r#type: Some(pane_type.to_string()),
            args_json: json!({ "root": root_file }).to_string(),
            ..create(PANE, in_new_tab("t1"))
        });
        let made = || control.ask(request.clone()).answer.outcome() == proto::Outcome::Done;
        until("a pane of the type", made, ());
        let input = Input::connect(daemon.socket_path());
        let client = daemon.api();
        Browser { daemon, control, _app: window, input, client, root, seen: None, steps: 0 }
    }

    /// Does one step, and returns how a call ended.
    fn does(&mut self, step: &Value) -> Value {
        self.steps += 1;
        if let Some(keys) = step["keys"].as_array() {
            for key in keys {
                let key = key.as_str().unwrap();
                let (code, text) = match key {
                    "enter" => (Key::Enter, ""),
                    "/" => (Key::Slash, "/"),
                    "b" => (Key::KeyB, "b"),
                    "h" => (Key::KeyH, "h"),
                    "j" => (Key::KeyJ, "j"),
                    "k" => (Key::KeyK, "k"),
                    _ => panic!("the test does not know the key {key}"),
                };
                press_in_rows(&mut self.input, PANE, code, text);
            }
        }
        if let Some(name) = step["write"].as_str() {
            std::fs::write(self.root.join(name), "new\n").unwrap();
        }
        let Some(name) = step["reveal"].as_str() else { return Value::Null };
        let path = self.root.join(name);
        let file = json!({ "daemon": identity(&self.daemon), "machine": "", "path": path });
        let operation = format!("reveal {}", self.steps);
        let asked = call(PANE, "reveal", &json!({ "file": file }), &operation, 20_000);
        let (outcome, _, why) = called(&mut self.client, asked);
        if outcome == api::Outcome::Done { json!("done") } else { json!({ "refused": why }) }
    }

    /// None while the pane has nothing to give, as a list that is not drawn yet.
    fn read(&mut self, asked: Pane) -> Option<Detail> {
        self.client.ask(on_pane(asked)).answer.detail
    }

    fn fields(&mut self, pane: &str) -> (Value, Option<String>) {
        let get = api::GetPaneFields { pane: pane.to_string(), field: None };
        let Some(Detail::PaneFields(held)) = self.read(Pane::Get(get)) else {
            return Default::default();
        };
        (held.fields.map_or(Value::Null, Value::from), held.revision)
    }

    /// The events that the browser told of since this was last asked.
    fn events(&mut self) -> Vec<Value> {
        let mut events = Vec::new();
        loop {
            let next = api::NextPaneEvent {
                pane: PANE.to_string(),
                name: Some("opened".to_string()),
                after: self.seen.clone(),
                wait_ms: 0,
            };
            let Some(Detail::PaneNews(news)) = self.read(Pane::NextEvent(next)) else {
                panic!("no news")
            };
            self.seen = Some(news.revision);
            match news.happened.and_then(|happened| happened.what) {
                Some(api::pane_type_event::What::Event(event)) => {
                    let value = event.value.map_or(Value::Null, Value::from);
                    events.push(json!({ "name": event.name, "value": value }));
                }
                _ => return events,
            }
        }
    }

    /// What the browser shows and keeps, with the same words for what every run has anew.
    fn now(&mut self) -> Value {
        let (fields, _) = self.fields(PANE);
        let viewer = fields["viewer"].as_str().map(str::to_string);
        let shown = viewer.as_ref().map(|viewer| self.fields(viewer).0["file"]["path"].take());
        let text = screen_text(&mut self.control, PANE);
        let rows: Vec<&str> = text.lines().skip(1).map(str::trim_end).collect();
        let title = record(&snapshot(&mut self.control), PANE).type_title.clone();
        let items = api::ListPaneItems { pane: PANE.to_string(), ..Default::default() };
        let items = match self.read(Pane::Items(items)) {
            Some(Detail::PaneItems(page)) => page.items.into_iter().map(Value::from).collect(),
            _ => Value::Null,
        };
        let mut now = json!({ "title": title, "rows": rows, "fields": fields, "items": items });
        if let Some(shown) = shown {
            now["viewer_shows"] = shown;
        }
        self.name_what_differs(&mut now, viewer.as_deref());
        now
    }

    fn name_what_differs(&self, value: &mut Value, viewer: Option<&str>) {
        match value {
            Value::String(text) => {
                if Some(text.as_str()) == viewer {
                    *text = "$VIEWER".to_string();
                }
                *text = text.replace(self.root.to_str().unwrap(), "$ROOT");
            }
            Value::Array(items) => {
                for item in items {
                    self.name_what_differs(item, viewer);
                }
            }
            Value::Object(parts) => {
                if parts.contains_key("daemon") && parts.contains_key("path") {
                    assert_eq!(parts["daemon"], identity(&self.daemon));
                    parts.retain(|name, _| name != "daemon" && name != "machine");
                    // How large a directory is depends on the file system.
                    if parts.get("kind").is_some_and(|kind| kind == "directory") {
                        parts.remove("size_bytes");
                    }
                }
                parts.remove("modified_at_ms");
                parts.values_mut().for_each(|part| self.name_what_differs(part, viewer));
            }
            _ => {}
        }
    }

    /// Takes a step, and returns what the browser shows once that is `so`, or after too long a wait.
    fn takes(&mut self, given: &Value, so: impl Fn(&Value) -> bool) -> Value {
        let mut ended = self.does(given);
        self.name_what_differs(&mut ended, None);
        let mut events = Vec::new();
        let deadline = Instant::now() + PATIENCE;
        loop {
            events.extend(self.events());
            let mut now = self.now();
            let mut told = Value::from(events.clone());
            self.name_what_differs(&mut told, None);
            now["events"] = told;
            if !ended.is_null() {
                now["ended"] = ended.clone();
            }
            if so(&now) || Instant::now() > deadline {
                return now;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn starts(&mut self) {
        let (_, opened_at) = self.fields(PANE);
        self.seen = opened_at;
    }

    /// Holds the browser to what came of each step in the recording.
    fn follows_the_recording(&mut self) {
        self.starts();
        let mut is_lost = false;
        Conformance::load("pane-program-browser.json").run_cases(|case| {
            if is_lost {
                return Err(CaseError::new("an earlier step went another way"));
            }
            let now = self.takes(&case.given, |now| *now == case.expect);
            is_lost = now != case.expect;
            Ok(now)
        });
    }

    /// Writes down what comes of each step, once nothing has changed for a while.
    fn records(&mut self, recording: &Path) {
        self.starts();
        let text = std::fs::read_to_string(recording).unwrap();
        let mut document: Value = serde_json::from_str(&text).unwrap();
        for case in document["cases"].as_array_mut().unwrap() {
            let last = RefCell::new((Value::Null, Instant::now()));
            let given = case["given"].clone();
            case["expect"] = self.takes(&given, |now| {
                let mut last = last.borrow_mut();
                if last.0 != *now {
                    *last = (now.clone(), Instant::now());
                }
                last.1.elapsed() > Duration::from_secs(1)
            });
        }
        std::fs::write(recording, serde_json::to_string_pretty(&document).unwrap() + "\n").unwrap();
    }
}

/// The browser whose code is the program that `provides` puts in the plugin's directory.
fn browser_of_a_program(provides: impl FnOnce(&Path)) -> Browser {
    Browser::opened("user.browser", |daemon, control| {
        let directory = daemon.root().join("plugin");
        std::fs::create_dir_all(&directory).unwrap();
        provides(&directory);
        let mut plugin = init_lua("");
        plugin.files.push(file("panes/browser.toml", BROWSER_TOML));
        plugin.directory = directory.display().to_string();
        pushed(control, vec![plugin], &Value::Null);
    })
}

#[test]
fn the_shipped_browser_does_what_is_recorded_of_it() {
    let mut browser = Browser::opened("files.browser", |_, _| {});
    if std::env::var_os(RECORDS).is_some() {
        browser.records(&repo_root().join("corpus/conformance/pane-program-browser.json"));
    } else {
        browser.follows_the_recording();
    }
}

#[test]
fn a_browser_in_rust_does_the_same() {
    let mut browser = browser_of_a_program(|directory| {
        // The harness around the test writes on stdout too, so the messages go by another way.
        let script = format!(
            "exec 3>&1 1>/dev/null\n{IS_PROGRAM}=1 exec '{}' --exact {PROGRAM}\n",
            std::env::current_exe().unwrap().display(),
        );
        write_script(&directory.join("pane-type-go"), &script);
    });
    browser.follows_the_recording();
}

const PROGRAM: &str = "pane_contract::the_program_of_the_browser_in_rust";

#[test]
fn the_program_of_the_browser_in_rust() {
    if std::env::var_os(IS_PROGRAM).is_some() {
        // SAFETY: the script that starts this opened it, and nothing else here knows of it.
        let to = unsafe { File::from_raw_fd(3) };
        browser_program::run(std::io::stdin(), to);
    }
}

#[test]
fn a_browser_in_go_does_the_same() {
    if Command::new("go").arg("version").output().is_err() {
        println!("skipped: Go is not installed, so extras/pane-type-go was not built");
        return;
    }
    let mut browser = browser_of_a_program(|directory| {
        let built = Command::new("go")
            .args(["build", "-o"])
            .arg(directory.join("pane-type-go"))
            .current_dir(repo_root().join("extras/pane-type-go"))
            .env("GOTOOLCHAIN", "local")
            .output()
            .unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    });
    browser.follows_the_recording();
}
