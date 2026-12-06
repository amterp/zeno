//! The Lua plugins beside the config file, read as the app reads them and pushed to a real daemon
//! by following it (`docs/lua-plugins.md`, section 10.2).

use std::path::{Path, PathBuf};

use muster_core::daemon_settings::DaemonSettings;
use muster_core::plugin_code::PluginCode;
use muster_daemon_client::follow::{Follower, Following};
use muster_daemon_proto as proto;
use muster_harness::requests::{create, in_new_tab, make, pane, session};
use muster_harness::{Daemon, until_some};
use proto::session_request::{ListPlugins, PluginStatus, Request as S};

/// A person's own rule, in the `init.lua` beside their config: compact an idle agent by how many
/// tokens its context holds rather than by how full it is.
const INIT_LUA: &str = r#"-- Compact an idle agent once its context holds 120k tokens, keeping the plan.
muster.on("pane.facts", function(ev)
  local pane = muster.pane(ev.pane)
  local tokens = muster.pane(ev.pane).facts.context_tokens
  if pane and pane.can.compact and pane.state == "idle" and tokens and tokens >= 120000 then
    pane:compact{
      operation = "tokens:" .. pane.pane .. ":" .. pane.context_generation, focus = "the plan",
      expect = pane:expect("context_generation"), unless = { "pending" },
    }
  end
end)
"#;

/// The rule runs for the panes under `work`, and the shipped compaction for those under `other`.
fn config(work: &Path, other: &Path) -> String {
    format!(
        "[plugins.compaction]\ncompact_at = 80\n\n[[directory]]\npath = \"{}\"\n\
         plugins.compaction.enabled = false\n\n\
         [[directory]]\npath = \"{}\"\nplugins.user.enabled = false\n",
        work.display(),
        other.display()
    )
}

fn follow(daemon: &Daemon) -> Follower {
    Follower::start(
        Following {
            socket: daemon.socket_path().to_path_buf(),
            client: "test".to_string(),
            daemon: "local".to_string(),
            remote: false,
            runs_core_actions: false,
        },
        std::sync::Arc::new(std::sync::Mutex::new(muster_core::mirror::Mirror::new())),
        std::sync::Arc::new(|_| {}),
    )
    .unwrap()
}

fn reports(control: &mut muster_harness::Control, pane_id: &str) {
    let report = proto::pane_request::Report {
        pane: pane_id.to_string(),
        harness: "claude".to_string(),
        context_used: Some(90.0),
        context_tokens_update: Some(
            proto::pane_request::report::ContextTokensUpdate::ContextTokens(150_000),
        ),
        ..Default::default()
    };
    let asked = control.ask(pane(proto::pane_request::Request::Report(report)));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
}

/// Who asked for each compaction: `(plugin, pane)`, from the daemon's log.
fn compactions_asked(daemon: &Daemon) -> Vec<(String, String)> {
    let log = std::fs::read_to_string(daemon.root().join("daemon.log")).unwrap_or_default();
    log.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| record["event"] == "plugin.intent" && record["intent"] == "compact")
        .map(|record| {
            let text = |key: &str| record[key].as_str().unwrap_or_default().to_string();
            (text("plugin"), text("pane"))
        })
        .collect()
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path).unwrap();
    std::fs::canonicalize(path).unwrap()
}

/// A ten-line rule in the user's `init.lua` takes the place of the shipped compaction for the
/// panes of one directory, by settings in their `config.toml`, and the shipped one goes on for
/// another's.
#[test]
fn a_rule_in_init_lua_replaces_the_shipped_compaction_for_one_directorys_panes() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    let work = canonical(&daemon.root().join("work"));
    let other = canonical(&daemon.root().join("other"));
    for (name, tab, directory) in [("p1", "t1", &work), ("p2", "t2", &other)] {
        let mut created = create(name, in_new_tab(tab));
        created.directory = Some(directory.display().to_string());
        make(&mut control, created);
    }
    daemon.run_agent("p1");
    daemon.run_agent("p2");

    let home = canonical(&daemon.root().join("app/.muster"));
    let text = config(&work, &other);
    std::fs::write(home.join("config.toml"), &text).unwrap();
    std::fs::write(home.join("init.lua"), INIT_LUA).unwrap();
    let parsed = muster_core::config::parse(&text).expect("the config parses");
    let settings = DaemonSettings {
        plugin_code: PluginCode::read(&home, None),
        ..DaemonSettings::from(&parsed)
    };
    let follower = follow(&daemon);
    follower.configure(&settings);
    until_some("the user's init.lua to run", || {
        let asked = control.ask(session(S::ListPlugins(ListPlugins {})));
        let Some(proto::answer::Detail::Plugins(plugins)) = asked.answer.detail else {
            return None;
        };
        plugins
            .plugins
            .iter()
            .any(|plugin| plugin.name == "user" && plugin.health() == proto::PluginHealth::Running)
            .then_some(())
    });

    reports(&mut control, "p1");
    reports(&mut control, "p2");
    until_some("both panes to be asked to compact", || {
        (compactions_asked(&daemon).len() >= 2).then_some(())
    });
    for plugin in ["user", "compaction"] {
        let status = S::PluginStatus(PluginStatus { name: plugin.to_string() });
        assert_eq!(control.ask(session(status)).outcome(), proto::Outcome::Done);
    }
    std::thread::sleep(std::time::Duration::from_secs(1));
    let mut asked = compactions_asked(&daemon);
    asked.sort();
    let expected = [("compaction", "p2"), ("user", "p1")]
        .map(|(plugin, pane)| (plugin.to_string(), pane.to_string()));
    assert_eq!(asked, expected);
}

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// Installs the package `name` under `home` as `muster package` does - its files in a version
/// directory with its record, and a link named for it - holding one plugin, `plugin`.
fn install_package(home: &Path, name: &str, plugin: &str) {
    use muster_core::packages::{PLUGINS, RECORD, Record, root};
    let version = root(home).join(".versions").join(name).join(COMMIT);
    let directory = version.join(PLUGINS).join(plugin);
    std::fs::create_dir_all(&directory).unwrap();
    let manifest = format!("name = \"{plugin}\"\nversion = \"2.0.0\"\napi = \"0.2\"\n");
    std::fs::write(directory.join("plugin.toml"), manifest).unwrap();
    std::fs::write(directory.join("init.lua"), "muster.store:set(\"loaded\", true)\n").unwrap();
    let record = Record {
        name: name.into(),
        source: "src".into(),
        commit: COMMIT.into(),
        replaces: Vec::new(),
    };
    std::fs::write(version.join(RECORD), record.to_toml()).unwrap();
    std::os::unix::fs::symlink(&version, root(home).join(name)).unwrap();
}

/// A plugin an installed package holds is pushed with the rest, loads on the daemon, and is
/// listed with the package and the commit it came from.
#[test]
fn a_package_plugin_is_pushed_and_listed_with_its_package_and_commit() {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    let home = canonical(&daemon.root().join("app/.muster"));
    install_package(&home, "widgets", "standup");
    let settings = DaemonSettings {
        plugin_code: PluginCode::read(&home, Some(&home)),
        ..DaemonSettings::default()
    };
    let follower = follow(&daemon);
    follower.configure(&settings);

    let standup = until_some("the package's plugin to run", || {
        let asked = control.ask(session(S::ListPlugins(ListPlugins {})));
        let Some(proto::answer::Detail::Plugins(plugins)) = asked.answer.detail else {
            return None;
        };
        plugins.plugins.into_iter().find(|plugin| {
            plugin.name == "standup" && plugin.health() == proto::PluginHealth::Running
        })
    });
    assert_eq!(standup.source(), proto::PluginSourceKind::Package);
    assert_eq!(standup.package, "widgets@0123456789ab");
}
