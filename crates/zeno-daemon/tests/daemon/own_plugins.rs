//! A plugin that ships with Zeno has no way in that a person's own plugin lacks
//! (`docs/pane-types.md`, section 1). Its tests run on it as it ships, and again on a copy under
//! another name among the person's plugins, with the one that ships turned off.

use proto::Outcome;
use proto::input_event::{self, Input as Event};
use proto::session_request::{DisablePlugin, EnablePlugin, PushedPlugin, Request as S};
use serde_json::json;
use zeno_harness::Input;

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

    fn open(&self, pane: &str, r#type: &str) {
        let what = format!("a pane of the type {}.{type}", self.plugin);
        let create = proto::pane_request::Create {
            r#type: Some(format!("{}.{type}", self.plugin)),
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
        provided.open("leader", "leader");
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

#[test]
fn turning_a_shipped_plugin_off_takes_its_types_and_actions_away() {
    shipped_and_copied("pair", PAIR, |provided| {
        let hello = format!("{}.hello", provided.plugin);
        let ran = provided.daemon.api().ask(run_action(&hello, None, None));
        assert_eq!(ran.outcome(), api::Outcome::Done, "{:?}", ran.answer);

        let mut control = provided.daemon.connect();
        let off = DisablePlugin { name: provided.plugin.clone(), all_user: false };
        expect(&mut control, session(S::DisablePlugin(off)), Outcome::Done);
        let ran = provided.daemon.api().ask(run_action(&hello, None, None));
        assert_eq!(ran.outcome(), api::Outcome::Refused, "{:?}", ran.answer);
        let create = proto::pane_request::Create {
            r#type: Some(format!("{}.leader", provided.plugin)),
            ..create("none", in_new_tab("t1"))
        };
        let refused = expect(&mut control, create_request(create), Outcome::Refused).answer;
        assert!(refused.reason.contains("It is turned off"), "{}", refused.reason);
    });
}
