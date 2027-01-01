//! A plugin that ships with Zeno has no way in that a person's own plugin lacks
//! (`docs/pane-types.md`, section 1). Its tests run on it as it ships, and again on a copy under
//! another name among the person's plugins, with the one that ships turned off.

use std::path::Path;

use proto::Outcome;
use proto::input_event::{self, Input as Event};
use proto::session_request::{DisablePlugin, EnablePlugin, PushedPlugin, Request as S};
use serde_json::{Value, json};
use zeno_core::input::Key;
use zeno_harness::Input;

use crate::lua_types::press_in_rows;
use crate::pane_calls::call;
use crate::pane_types::{FAULT, taken_over_with};
use crate::persistence::{record, state_file, stop};
use crate::plugins::run_action;
use crate::pushed_plugins::{file, pushed};
use crate::reopen::{close, reopened};
use crate::support::*;
use crate::workspace::{configure, put};

/// The copy's name, which the tests of a plugin may not find anywhere but in its types.
const COPY: &str = "mine";

enum Code {
    Started,
    WentOn,
}

/// A daemon where the plugin under test runs as `plugin`.
struct Provided {
    daemon: Daemon,
    plugin: String,
}

impl Provided {
    fn shipped(name: &str, files: &[(&str, &str)]) -> Provided {
        let binary = env!("CARGO_BIN_EXE_zeno-daemon");
        let daemon = Daemon::start_with_plugins(binary, &[(name, files)]);
        configure(&mut daemon.connect());
        Provided { daemon, plugin: name.to_string() }
    }

    fn copied(name: &str, files: &[(&str, &str)]) -> Provided {
        let Provided { daemon, .. } = Provided::shipped(name, files);
        let provided = Provided { daemon, plugin: COPY.to_string() };
        provided.push(name, files);
        provided
    }

    /// Sends the copy as the app does, with the plugin that ships turned off.
    fn push(&self, name: &str, files: &[(&str, &str)]) {
        let named = |text: &str| {
            let renamed = text.replace(&format!("name = {name:?}"), &format!("name = {COPY:?}"));
            assert_ne!(renamed, text, "the manifest does not give the name as expected");
            renamed
        };
        let files = files.iter().map(|(path, text)| match *path {
            "plugin.toml" => file(path, &named(text)),
            _ => file(path, text),
        });
        let copy = PushedPlugin {
            source: proto::PluginSourceKind::Local.into(),
            name: COPY.to_string(),
            files: files.collect(),
            ..PushedPlugin::default()
        };
        let off = json!({ "plugins": { name: { "enabled": false } } });
        let mut control = self.daemon.connect();
        let plugins = pushed(&mut control, vec![copy], &off);
        for (name, health) in
            [(name, proto::PluginHealth::Disabled), (COPY, proto::PluginHealth::Running)]
        {
            assert_eq!(crate::plugins::health(&plugins, name), health, "{plugins:?}");
        }
    }

    fn open(&self, pane: &str, r#type: &str, args: &Value) {
        let what = format!("a pane of the type {}.{type}", self.plugin);
        let create = proto::pane_request::Create {
            r#type: Some(format!("{}.{type}", self.plugin)),
            args_json: args.to_string(),
            ..create(pane, in_new_tab("t1"))
        };
        let mut control = self.daemon.connect();
        let made = || control.ask(create_request(create.clone())).answer.outcome() == Outcome::Done;
        until(&what, made, ());
        put(&mut control, "window-1", &["t1"]);
    }

    fn press(&self, pane: &str, chord: &str) {
        let key = input_event::TypeKey { chord: chord.to_string() };
        Input::connect(self.daemon.socket_path()).send(pane, Event::TypeKey(key));
    }

    fn until_titled(&self, pane: &str, title: &str) {
        let mut control = self.daemon.connect();
        let titled = |control: &mut Control| record(&snapshot(control), pane).type_title.clone();
        until(
            &format!("{pane} to be called {title:?}"),
            || titled(&mut control) == title,
            || titled(&mut self.daemon.connect()),
        );
    }

    /// The pane of the type `type`, which another pane opened.
    fn opened(&self, r#type: &str) -> String {
        let named = format!("{}.{type}", self.plugin);
        let mut control = self.daemon.connect();
        let mut found = None;
        until(
            &format!("a pane of the type {named}"),
            || {
                let panes = snapshot(&mut control).panes;
                let of_type = |pane: &&proto::Pane| {
                    pane.r#type.as_ref().is_some_and(|r#type| r#type.name == named)
                };
                found = panes.iter().find(of_type).map(|pane| pane.pane.clone());
                found.is_some()
            },
            (),
        );
        found.unwrap()
    }

    /// Takes the daemon and its panes through everything that starts a type's code again, and a
    /// refused handoff, through which the code goes on. It calls `check` after each, saying which of
    /// the two `pane`'s code has to have done. `check` returns what the state file has to hold, and
    /// how often, before the daemon may be killed.
    fn survives(
        &mut self,
        pane: &str,
        mut check: impl FnMut(&Provided, &str, Code) -> (String, usize),
    ) {
        check(self, "it opened", Code::Started);
        // Turning on a plugin that runs does nothing.
        let off = DisablePlugin { name: self.plugin.clone(), all_user: false };
        let on = EnablePlugin { name: self.plugin.clone() };
        for request in [S::DisablePlugin(off), S::EnablePlugin(on)] {
            expect(&mut self.daemon.connect(), session(request), Outcome::Done);
        }
        let (needle, times) = check(self, "its plugin was turned off and on", Code::Started);

        let state = state_file(&self.daemon);
        let saved = || written(&state).matches(&needle).count() >= times;
        until(&format!("{needle} to be saved {times} times"), saved, || written(&state));
        self.daemon.kill();
        self.daemon.restart();
        check(self, "the daemon was killed", Code::Started);

        close(&mut self.daemon.connect(), pane);
        reopened(&mut self.daemon.connect(), pane, "t2");
        check(self, "a reopen", Code::Started);

        let mut control = self.daemon.connect();
        stop(&mut self.daemon, &mut control);
        self.daemon.restart();
        check(self, "a restart", Code::Started);

        let over = self.daemon.replace(None);
        assert_eq!(over.outcome(), Outcome::Done, "{over:?}");
        check(self, "a handoff", Code::Started);

        let refused = taken_over_with(&mut self.daemon, &format!("{FAULT}=accept-1.31"));
        assert_eq!(refused.outcome(), Outcome::Refused, "{refused:?}");
        check(self, "a daemon without types refused", Code::WentOn);
    }
}

/// Runs `check` on the plugin as it ships and on the copy of it.
fn shipped_and_copied(name: &str, files: &[(&str, &str)], check: impl Fn(Provided)) {
    check(Provided::shipped(name, files));
    check(Provided::copied(name, files));
}

/// One pane leads and the other, which it opened, follows.
const PAIR: &[(&str, &str)] = &[
    ("plugin.toml", "name = \"pair\"\nversion = \"1.0.0\"\napi = \"0.14\"\n"),
    (
        "init.lua",
        "zeno.action('hello', { title = 'Hello' }, function() return zeno.plugin.name end)",
    ),
    (
        "panes/leader.lua",
        "return {
           content = 'shell',
           fields = {
             count = { type = 'int', default = 0 },
             follower = { type = 'pane', optional = true },
           },
           title = function(view)
             return 'leads ' .. view.fields.count .. ', ' .. (view.scratch.presses or 0) .. ' new'
           end,
           changed = {
             count = function(view)
               zeno.pane.call_latest(view.fields.follower, 'show', { count = view.fields.count })
             end,
           },
           keys = {
             ['cmd+o'] = function(view)
               view.fields.follower = view:open_pane{ type = zeno.plugin.name .. '.follower' }
             end,
             ['cmd+j'] = function(view)
               view.scratch.presses = (view.scratch.presses or 0) + 1
               view.fields.count = view.fields.count + 1
             end,
           },
         }",
    ),
    (
        "panes/follower.lua",
        "return {
           content = 'shell',
           fields = { count = { type = 'int', default = 0 } },
           title = function(view) return 'follows ' .. view.fields.count end,
           methods = {
             show = {
               args = { count = 'int' },
               run = function(view, args) view.fields.count = args.count end,
             },
           },
         }",
    ),
];

#[test]
fn a_pane_and_the_one_that_it_drives_survive_in_a_shipped_plugin_and_in_a_copy() {
    shipped_and_copied("pair", PAIR, |mut provided| {
        provided.open("leader", "leader", &json!({}));
        provided.until_titled("leader", "leads 0, 0 new");
        provided.press("leader", "cmd+o");
        let follower = provided.opened("follower");
        let mut count = 0;
        let mut new = 0;
        provided.survives("leader", |provided, after, code| {
            println!("after {after}");
            if matches!(code, Code::Started) {
                new = 0;
            }
            provided.until_titled("leader", &format!("leads {count}, {new} new"));
            provided.until_titled(&follower, &format!("follows {count}"));
            count += 1;
            new += 1;
            provided.press("leader", "cmd+j");
            provided.until_titled("leader", &format!("leads {count}, {new} new"));
            provided.until_titled(&follower, &format!("follows {count}"));
            (format!("\"count\": {count}"), 2)
        });
    });
}

/// The plugin that Zeno ships.
pub(crate) const FILES: &[(&str, &str)] = &[
    ("plugin.toml", include_str!("../../../../plugins/files/plugin.toml")),
    ("init.lua", include_str!("../../../../plugins/files/init.lua")),
    ("panes/browser.lua", include_str!("../../../../plugins/files/panes/browser.lua")),
    ("panes/viewer.lua", include_str!("../../../../plugins/files/panes/viewer.lua")),
];

/// A directory with `f01.txt` up to `count`, each of 200 lines, and the arguments of a browser of it.
fn directory_of(provided: &Provided, count: usize) -> Value {
    let directory = provided.daemon.root().join("browsed");
    std::fs::create_dir_all(&directory).unwrap();
    for number in 1..=count {
        let lines: Vec<String> = (1..=200).map(|line| format!("{line} of f{number:02}")).collect();
        std::fs::write(directory.join(format!("f{number:02}.txt")), lines.join("\n")).unwrap();
    }
    let daemon = crate::api_linked::identity(&provided.daemon);
    json!({ "root": { "daemon": daemon, "machine": "", "path": directory } })
}

/// Opens a browser as `browser`, types `filter` into it, and opens a viewer of its first file beside
/// it, whose id this returns.
fn browsing(provided: &Provided, count: usize, filter: &[(Key, &str)]) -> String {
    provided.open("browser", "browser", &directory_of(provided, count));
    until_text(&mut provided.daemon.connect(), "browser", "f01.txt");
    let mut input = Input::connect(provided.daemon.socket_path());
    if !filter.is_empty() {
        press_in_rows(&mut input, "browser", Key::Slash, "/");
        for (key, text) in filter {
            press_in_rows(&mut input, "browser", *key, text);
        }
        press_in_rows(&mut input, "browser", Key::Enter, "");
    }
    press_in_rows(&mut input, "browser", Key::Enter, "");
    let viewer = provided.opened("viewer");
    provided.until_titled(&viewer, "f01.txt");
    viewer
}

#[test]
fn a_file_browser_and_its_viewer_keep_their_place() {
    shipped_and_copied("files", FILES, |mut provided| {
        let viewer = browsing(&provided, 12, &[(Key::KeyF, "f"), (Key::Digit0, "0")]);
        let mut round = 0;
        provided.survives("browser", |provided, after, _| {
            println!("after {after}");
            let is_at = |file: usize, top: usize| {
                let name = format!("f{file:02}.txt");
                let held = || {
                    let browser = fields(&provided.daemon, "browser");
                    let shown = fields(&provided.daemon, &viewer);
                    let path = |held: &Value| {
                        held["path"]
                            .as_str()
                            .and_then(|path| path.rsplit('/').next().map(String::from))
                    };
                    json!([
                        path(&browser["root"]),
                        browser["filter"],
                        path(&browser["selected"]),
                        browser["viewer"],
                        path(&shown["file"]),
                        shown["top"],
                    ])
                };
                let wanted = json!(["browsed", "f0", name, viewer, name, top]);
                until(
                    &format!("both to be at {wanted}"),
                    || held() == wanted,
                    || held().to_string(),
                );
                let first = format!("{top} of f{file:02}");
                until_text(&mut provided.daemon.connect(), &viewer, &first);
            };
            is_at(round + 1, round + 1);
            until_running(&provided.daemon, "browser", &format!("{after} {round}"));
            round += 1;
            let mut input = Input::connect(provided.daemon.socket_path());
            press_in_rows(&mut input, "browser", Key::KeyJ, "j");
            is_at(round + 1, 1);
            for _ in 0..round {
                press_in_rows(&mut input, &viewer, Key::KeyJ, "j");
            }
            is_at(round + 1, round + 1);
            (format!("\"top\": {}", round + 1), 1)
        });
    });
}

#[test]
fn a_file_browser_opens_in_the_directory_of_the_pane_that_asks() {
    shipped_and_copied("files", FILES, |provided| {
        let root = directory_of(&provided, 1)["root"]["path"].clone();
        let shell = proto::pane_request::Create {
            directory: root.as_str().map(str::to_string),
            ..create("shell", in_new_tab("t1"))
        };
        let mut control = provided.daemon.connect();
        make(&mut control, shell);
        put(&mut control, "window-1", &["t1"]);

        let open = format!("{}.open", provided.plugin);
        let ran = provided.daemon.api().ask(run_action(&open, None, Some("shell")));
        assert_eq!(ran.outcome(), api::Outcome::Done, "{:?}", ran.answer);
        let browser = provided.opened("browser");
        until_text(&mut control, &browser, "f01.txt");
        let shape = tab_shape(&mut control, "t1");
        assert!(shape.contains("shell") && shape.contains(&browser), "{shape}");
    });
}

#[test]
fn a_viewer_ends_on_the_file_that_many_fast_keys_reach() {
    shipped_and_copied("files", FILES, |provided| {
        let viewer = browsing(&provided, 60, &[]);
        let mut input = Input::connect(provided.daemon.socket_path());
        for _ in 1..50 {
            press_in_rows(&mut input, "browser", Key::KeyJ, "j");
        }
        until_text(&mut provided.daemon.connect(), &viewer, "1 of f50");
        provided.until_titled(&viewer, "f50.txt");
    });
}

/// Waits until a browser's code answers. A key that comes before that goes nowhere, and the rows on
/// screen may still be those of the code before it.
fn until_running(daemon: &Daemon, browser: &str, operation: &str) {
    let mut client = daemon.api();
    let machine = crate::api_linked::identity(daemon);
    let none = json!({ "file": { "daemon": machine, "machine": "", "path": "/none" } });
    let mut tries = 0;
    let said = std::cell::RefCell::default();
    let answers = || {
        tries += 1;
        let asked = call(browser, "reveal", &none, &format!("{operation} {tries}"), 10_000);
        *said.borrow_mut() = format!("{:?}", client.ask(on_pane(asked)).answer);
        said.borrow().contains("/none is not there")
    };
    until("the browser's code to answer", answers, || said.borrow().clone());
}

/// Typed in one go, so the keys after the first come while the big directory is still being read.
#[test]
fn keys_typed_ahead_act_on_the_directory_that_return_goes_into() {
    shipped_and_copied("files", FILES, |provided| {
        let args = directory_of(&provided, 0);
        let big = Path::new(args["root"]["path"].as_str().unwrap()).join("big");
        std::fs::create_dir(&big).unwrap();
        for number in 1..=5000 {
            std::fs::write(big.join(format!("f{number:04}.txt")), "text").unwrap();
        }
        provided.open("browser", "browser", &args);
        until_text(&mut provided.daemon.connect(), "browser", "big");
        let mut input = Input::connect(provided.daemon.socket_path());
        press_in_rows(&mut input, "browser", Key::Enter, "");
        press_in_rows(&mut input, "browser", Key::KeyJ, "j");
        press_in_rows(&mut input, "browser", Key::Enter, "");
        provided.until_titled(&provided.opened("viewer"), "f0002.txt");
    });
}

fn fields(daemon: &Daemon, pane: &str) -> Value {
    let get = api::GetPaneFields { pane: pane.to_string(), field: None };
    let answer = daemon.api().ask(on_pane(api::pane_request::Request::Get(get))).answer;
    let Some(api::answer::Detail::PaneFields(held)) = answer.detail else { return Value::Null };
    held.fields.map_or(Value::Null, Value::from)
}

#[test]
fn turning_a_shipped_plugin_off_takes_its_types_and_actions_away() {
    for (name, files, action, types) in [
        ("pair", PAIR, "hello", ["leader", "follower"]),
        ("files", FILES, "open", ["browser", "viewer"]),
    ] {
        shipped_and_copied(name, files, |provided| {
            let action = format!("{}.{action}", provided.plugin);
            let ran = provided.daemon.api().ask(run_action(&action, None, None));
            assert_eq!(ran.outcome(), api::Outcome::Done, "{:?}", ran.answer);

            let mut control = provided.daemon.connect();
            let off = DisablePlugin { name: provided.plugin.clone(), all_user: false };
            expect(&mut control, session(S::DisablePlugin(off)), Outcome::Done);
            let ran = provided.daemon.api().ask(run_action(&action, None, None));
            assert_eq!(ran.outcome(), api::Outcome::Refused, "{:?}", ran.answer);
            for r#type in types {
                let create = proto::pane_request::Create {
                    r#type: Some(format!("{}.{type}", provided.plugin)),
                    ..create("none", in_new_tab("t1"))
                };
                let refused = expect(&mut control, create_request(create), Outcome::Refused).answer;
                assert!(refused.reason.contains("It is turned off"), "{}", refused.reason);
            }
        });
    }
}
