use std::time::Duration;

use serde_json::json;
use zeno_lua::Limits;
use zeno_lua::host::{PluginId, PluginSettings, Settings};
use zeno_lua::loader::{Layer, PluginSource};
use zeno_lua::runtime::{Call, Caller, Health, LoadOutcome, NotLoaded, Outcome};
use zeno_lua::{PLUGIN_API, PLUGIN_API_MINIMUM};
use zeno_msg::Delivery;

use crate::bench::{Bench, local, plugin, plugin_in};

const FAILS_ON_REQUEST: &str = "zeno.on('pane.facts', function(ev) \
    local facts = zeno.pane(ev.pane).facts if facts and facts.other and facts.other.fail == 'true' then error('asked to fail') end end)";

#[test]
fn a_plugin_outside_the_served_api_range_is_not_loaded() {
    for api in ["0.1", "0.99", "1.0"] {
        let plugin = PluginSource::in_memory(
            &format!("name = \"outside\"\napi = \"{api}\"\n"),
            &[("init.lua", "error('ran')")],
            Layer::Local,
        )
        .unwrap();
        let versions = format!(
            "It declares API {api}. This Zeno serves {PLUGIN_API_MINIMUM} through {PLUGIN_API}."
        );
        assert_eq!(
            zeno_lua::check::check(&plugin).errors,
            [format!("the plugin was not loaded: needs_api. {versions}")]
        );
        let mut bench = Bench::new();
        let reports = bench.load(&[plugin]);
        assert_eq!(
            reports[0].outcome,
            LoadOutcome::NotLoaded(NotLoaded::NeedsApi(api.parse().unwrap()))
        );
        let status = bench.status("outside");
        assert_eq!(status.health, Health::NotLoaded);
        assert_eq!(status.problem.unwrap(), versions);
        assert_eq!(bench.logged("plugin.not_loaded")[0]["reason"], "needs_api");
    }
}

#[test]
fn a_plugin_sees_the_api_version_as_a_string() {
    let mut bench = Bench::new();
    bench.load(&[plugin(
        "version",
        "assert(type(zeno.api_version) == 'string') print(zeno.api_version)",
    )]);
    assert_eq!(bench.printed(), [PLUGIN_API.to_string()]);
}

#[test]
fn a_later_layers_plugin_replaces_an_earlier_one_whole() {
    let mut bench = Bench::new();
    let reports = bench.load(&[
        plugin_in(Layer::Local, "greeter", "print('local')"),
        plugin_in(Layer::Builtin, "greeter", "print('builtin') zeno.on('resync', print)"),
        plugin_in(Layer::Builtin, "other", "print('other')"),
    ]);
    assert_eq!(bench.printed(), ["other", "local"]);
    let shadowed = reports
        .iter()
        .find(|report| report.layer == Layer::Builtin && report.plugin.as_str() == "greeter");
    assert_eq!(shadowed.unwrap().outcome, LoadOutcome::NotLoaded(NotLoaded::Shadowed));
    let status = bench.status("greeter");
    assert_eq!(
        (status.layer, status.shadows, status.listeners.len()),
        (Layer::Local, Some(Layer::Builtin), 0)
    );
}

/// Settings that give the plugin `subject` `root`.
fn settings(root: serde_json::Value) -> Settings {
    let serde_json::Value::Object(root) = root else { panic!("settings must be an object") };
    let subject = PluginSettings { root, ..PluginSettings::default() };
    Settings { plugins: [("subject".to_string(), subject)].into(), ..Settings::default() }
}

#[test]
fn a_plugin_turned_off_or_given_a_wrong_setting_does_not_run() {
    let mut bench = Bench::new();
    let source = [plugin("subject", "print('ran')")];
    let reports = bench.runtime.load(&source, &settings(json!({ "enabled": false })));
    assert_eq!(reports[0].outcome, LoadOutcome::NotLoaded(NotLoaded::Disabled));

    let reports = bench.runtime.load(&source, &settings(json!({ "volume": 11 })));
    let LoadOutcome::Failed { error } = &reports[0].outcome else { panic!("{reports:?}") };
    assert!(error.contains("`volume` is not a setting"), "{error}");
    assert!(bench.printed().is_empty());

    bench.runtime.configure(&Settings::default());
    assert_eq!(bench.printed(), ["ran"]);
}

#[test]
fn a_plugin_can_declare_validated_group_defaults() {
    Bench::running(
        r#"zeno.group_defaults{
            default = { delivery = "when_idle", ring = { ["*"] = {} }, may_override = {} },
            named = { Review = { allow = { director = { "builder" } } } },
        }"#,
    );
}

#[test]
fn a_group_defaults_declaration_with_invalid_rules_fails_to_load() {
    for (spec, reason) in [
        ("{ default = { deliver = 'now' } }", "unknown policy field"),
        ("{ named = { Review = {}, review = {} } }", "same group name"),
        ("{ default = { membership = { 'with a space' } } }", "invalid participant"),
    ] {
        let mut bench = Bench::new();
        let reports = bench.load(&[plugin("subject", &format!("zeno.group_defaults{spec}"))]);
        let LoadOutcome::Failed { error } = &reports[0].outcome else { panic!("{reports:?}") };
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn group_defaults_merge_field_by_field_and_fall_back_when_a_provider_is_lost() {
    let mut bench = Bench::new();
    let builtin = plugin_in(
        Layer::Builtin,
        "conversation",
        r#"zeno.group_defaults{
            default = { delivery = "when_idle" },
            named = { audit = { may_override = {} }, Review = { may_override = {"parent"} } },
        }"#,
    );
    bench.load(&[
        builtin.clone(),
        plugin(
            "mine",
            r#"zeno.group_defaults{
                default = { membership = { "director" } },
                named = { review = { may_override = {} } },
            }"#,
        ),
    ]);
    let defaults = bench.runtime.group_defaults();
    let default = defaults.resolve(None);
    assert_eq!(default.delivery, Delivery::WhenIdle, "a field left out does not replace");
    assert_eq!(default.membership, ["director"]);
    let review = defaults.resolve(Some("REVIEW"));
    assert_eq!(review.may_override, Some(Vec::new()), "an empty list replaces");
    assert_eq!(review.delivery, Delivery::WhenIdle, "a named rule keeps the default's fields");
    assert_eq!(review.membership, ["director"]);
    assert_eq!(defaults.resolve(Some("audit")).may_override, Some(Vec::new()));

    let mine = PluginId::new("mine").unwrap();
    let revision = bench.runtime.group_defaults_revision();
    bench.runtime.disable(&mine);
    assert_ne!(bench.runtime.group_defaults_revision(), revision);
    let defaults = bench.runtime.group_defaults();
    assert_eq!(defaults.resolve(None).membership, ["*"]);
    assert_eq!(defaults.resolve(Some("review")).may_override, Some(vec!["parent".to_string()]));

    bench.runtime.enable(&mine);
    assert_eq!(bench.runtime.group_defaults().resolve(None).membership, ["director"]);
    bench.load(&[
        builtin,
        plugin("mine", "zeno.group_defaults{ default = { delivery = 'now' } }; error('broken')"),
    ]);
    let default = bench.runtime.group_defaults().resolve(None);
    assert_eq!(default.delivery, Delivery::WhenIdle);
    assert_eq!(default.membership, ["*"]);
}

#[test]
fn within_a_layer_the_plugin_later_in_name_order_wins_a_field() {
    let mut bench = Bench::new();
    bench.load(&[
        plugin("zebra", "zeno.group_defaults{ default = { delivery = 'now' } }"),
        plugin("aardvark", "zeno.group_defaults{ default = { delivery = 'when_idle' } }"),
        plugin_in(Layer::Builtin, "zz", "zeno.group_defaults{ default = { paused = true } }"),
    ]);
    let default = bench.runtime.group_defaults().resolve(None);
    assert_eq!(default.delivery, Delivery::Now);
    assert!(default.paused);
}

#[test]
fn a_config_changed_listener_may_declare_again_and_no_other_handler_may() {
    let mut bench = Bench::running(
        r#"local declared = 0
        local function declare()
          declared = declared + 1
          zeno.group_defaults{ default = { delivery = declared > 1 and "when_idle" or "now" } }
        end
        declare()
        zeno.on("config.changed", declare)
        zeno.on("pane.facts", function()
          local ok, error = pcall(zeno.group_defaults, { default = {} })
          print(ok, error)
        end)"#,
    );
    assert_eq!(bench.runtime.group_defaults().resolve(None).delivery, Delivery::Now);
    let mut settings = Settings::default();
    settings.plugins.insert(
        "subject".into(),
        PluginSettings {
            root: json!({ "enabled": true }).as_object().unwrap().clone(),
            ..PluginSettings::default()
        },
    );
    let revision = bench.runtime.group_defaults_revision();
    bench.runtime.configure(&settings);
    assert_ne!(bench.runtime.group_defaults_revision(), revision);
    assert_eq!(bench.runtime.group_defaults().resolve(None).delivery, Delivery::WhenIdle);

    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));
    let printed = bench.printed();
    let refused = printed.last().unwrap();
    assert!(refused.starts_with("false") && refused.contains("config.changed"), "{printed:?}");
    assert_eq!(bench.runtime.group_defaults().resolve(None).delivery, Delivery::WhenIdle);
}

#[test]
fn a_state_file_from_a_newer_build_keeps_the_plugin_from_loading_and_is_left_alone() {
    let mut bench = Bench::new();
    let id = local("subject");
    let newer = br#"{"version": 99, "plugin": "subject", "global": {"kept": true}}"#.to_vec();
    bench.store.write_file(&id, newer.clone());
    let reports = bench.load(&[plugin("subject", "zeno.store:set('wrote', true)")]);
    assert_eq!(reports[0].outcome, LoadOutcome::NotLoaded(NotLoaded::StoreNewer));
    bench.runtime.flush();
    assert_eq!(bench.store.file(&id), Some(newer));
}

#[test]
fn a_state_file_that_cannot_be_read_starts_the_plugin_empty() {
    let mut bench = Bench::new();
    bench.store.write_file(&local("subject"), b"not json".to_vec());
    bench.load(&[plugin("subject", "print(zeno.store:get('kept'))")]);
    assert_eq!(bench.printed(), ["nil"]);
    assert_eq!(bench.logged("plugin.store.corrupt").len(), 1);
}

#[test]
fn five_failures_in_a_row_stop_a_handler_and_a_reload_starts_it_again() {
    let mut bench = Bench::running(FAILS_ON_REQUEST);
    let otter = bench.pane("otter");
    for _ in 0..4 {
        bench.facts(&otter, json!({ "fail": true }));
    }
    bench.facts(&otter, json!({}));
    for _ in 0..4 {
        bench.facts(&otter, json!({ "fail": true }));
    }
    assert_eq!(bench.status("subject").health, Health::Ok);
    bench.facts(&otter, json!({ "fail": true }));

    let status = bench.status("subject");
    assert_eq!(status.health, Health::Degraded);
    assert_eq!(status.disabled[0].handler, "on(\"pane.facts\")");
    assert_eq!(status.disabled[0].at, "init.lua:1");
    assert_eq!(status.disabled[0].last_error, "init.lua:1: asked to fail");
    assert!(status.problem.unwrap().contains("failed 9 times and was stopped"));
    assert_eq!(bench.logged("plugin.handler.error").len(), 1, "one line for the first failure");
    assert_eq!(bench.logged("plugin.handler.disabled").len(), 1);

    bench.runtime.reload(&PluginId::new("subject").unwrap());
    assert_eq!(bench.status("subject").health, Health::Ok);
}

/// The person is told once per plugin per load (`docs/lua-plugins.md`, section 7.3), and
/// `enable` on a degraded plugin reloads it, as the notice tells them to run.
#[test]
fn a_stopped_handler_is_told_once_per_load_and_enable_brings_it_back() {
    let two_listeners = "zeno.on('pane.facts', function() error('asked to fail') end) \
        zeno.on('pane.facts', function() error('also failing') end)";
    let mut bench = Bench::running(two_listeners);
    let otter = bench.pane("otter");
    for _ in 0..5 {
        bench.facts(&otter, json!({}));
    }
    let stopped = bench.runtime.take_stopped();
    assert_eq!(stopped.len(), 1, "two listeners stopped, one notice: {stopped:?}");
    assert_eq!(stopped[0].plugin.as_str(), "subject");
    assert_eq!(stopped[0].what, "a listener stopped");
    assert!(stopped[0].detail.contains("init.lua:1") && stopped[0].detail.contains("5 times"));
    assert!(bench.runtime.take_stopped().is_empty(), "taken once");

    let subject = PluginId::new("subject").unwrap();
    bench.runtime.enable(&subject);
    assert_eq!(bench.status("subject").health, Health::Ok, "enable reloaded it");
    for _ in 0..5 {
        bench.facts(&otter, json!({}));
    }
    assert_eq!(bench.runtime.take_stopped().len(), 1, "told again after the reload");
}

#[test]
fn a_load_that_fails_is_told_once_until_its_error_changes() {
    let mut bench = Bench::new();
    bench.load(&[plugin("subject", "error('broken')")]);
    let stopped = bench.runtime.take_stopped();
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0].what, "it did not load");
    bench.runtime.reload(&PluginId::new("subject").unwrap());
    assert!(bench.runtime.take_stopped().is_empty(), "the same error again");
    bench.load(&[plugin("subject", "error('broken differently')")]);
    assert_eq!(bench.runtime.take_stopped().len(), 1);
}

#[test]
fn the_same_load_error_is_told_once_in_ten_minutes_whatever_happens_between() {
    let mut bench = Bench::new();
    let broken = [plugin("subject", "error('broken')")];
    bench.load(&broken);
    assert_eq!(bench.runtime.take_stopped().len(), 1);

    bench.load(&[plugin("subject", "")]);
    bench.load(&broken);
    assert!(bench.runtime.take_stopped().is_empty(), "told again after a fix");
    bench.load(&[plugin("subject", "error('another way')")]);
    assert_eq!(bench.runtime.take_stopped().len(), 1, "another error is news");
    bench.load(&broken);
    assert!(bench.runtime.take_stopped().is_empty(), "told again after another error");

    bench.advance(zeno_lua::runtime::LOAD_ERROR_RETELL);
    bench.load(&[plugin("subject", "")]);
    bench.load(&broken);
    assert_eq!(bench.runtime.take_stopped().len(), 1, "not told again once the time passed");
}

#[test]
fn a_plugin_turned_away_before_loading_is_told_once_in_ten_minutes() {
    let mut bench = Bench::new();
    let id = PluginId::new("subject").unwrap();
    bench.runtime.note_rejected(&id, Layer::Local, "its plugin.toml names a key nobody reads");
    let stopped = bench.runtime.take_stopped();
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0].what, "it was not taken");
    assert!(stopped[0].detail.contains("plugin.toml"), "{:?}", stopped[0]);
    bench.runtime.note_rejected(&id, Layer::Local, "its plugin.toml names a key nobody reads");
    assert!(bench.runtime.take_stopped().is_empty());
}

#[test]
fn ten_failures_in_ten_minutes_stop_a_handler_that_sometimes_succeeds() {
    let mut bench = Bench::running(FAILS_ON_REQUEST);
    let otter = bench.pane("otter");
    for _ in 0..9 {
        bench.facts(&otter, json!({ "fail": true }));
        bench.facts(&otter, json!({}));
    }
    assert_eq!(bench.status("subject").health, Health::Ok);
    bench.facts(&otter, json!({ "fail": true }));
    assert_eq!(bench.status("subject").health, Health::Degraded);
}

#[test]
fn a_disabled_plugin_stays_off_through_a_load_until_it_is_enabled_and_keeps_its_store() {
    let mut bench = Bench::new();
    let id = PluginId::new("subject").unwrap();
    let source = [plugin(
        "subject",
        "zeno.store:set('loads', (zeno.store:get('loads') or 0) + 1) \
         print(zeno.store:get('loads'))",
    )];
    bench.load(&source);

    let report = bench.runtime.disable(&id).unwrap();
    assert_eq!(report.outcome, LoadOutcome::NotLoaded(NotLoaded::TurnedOff));
    assert_eq!(bench.status("subject").health, Health::Disabled);
    assert_eq!(bench.logged("plugin.unloaded")[0]["why"], "disabled");
    bench.load(&source);
    assert_eq!(bench.printed(), ["1"], "a disabled plugin ran again at a load");

    bench.runtime.enable(&id);
    assert_eq!(bench.printed(), ["1", "2"], "the store did not survive the disable");
    assert_eq!(bench.status("subject").health, Health::Ok);
}

#[test]
fn disabling_every_user_plugin_leaves_built_in_ones_running_and_lets_one_back_on() {
    let mut bench = Bench::new();
    let sources = [
        plugin_in(Layer::Builtin, "shipped", "print('shipped')"),
        plugin_in(Layer::Local, "mine", "print('mine')"),
    ];
    bench.load(&sources);
    bench.runtime.disable_all_user();
    bench.load(&sources);
    assert_eq!(bench.printed(), ["shipped", "mine"]);
    assert_eq!(bench.status("mine").health, Health::Disabled);

    bench.runtime.enable(&PluginId::new("mine").unwrap());
    bench.load(&sources);
    assert_eq!(bench.printed(), ["shipped", "mine", "mine"]);
}

#[test]
fn forgetting_removes_the_state_of_a_plugin_that_is_gone_and_refuses_one_that_is_installed() {
    let mut bench = Bench::new();
    let id = local("subject");
    bench.load(&[plugin("subject", "zeno.store:set('kept', true)")]);
    bench.runtime.flush();
    assert!(bench.store.file(&id).is_some());

    let refused = bench.runtime.forget(&id.name, &[]).unwrap_err();
    assert!(refused.contains("is installed"), "{refused}");
    bench.load(&[]);
    let elsewhere = bench.runtime.forget(&id.name, std::slice::from_ref(&id)).unwrap_err();
    assert!(elsewhere.contains("is installed"), "{elsewhere}");
    bench.runtime.forget(&id.name, &[]).unwrap();
    assert_eq!(bench.store.file(&id), None);
}

/// A package's plugin of a built-in plugin's name runs in its place only when the package's
/// `replaces` lists that name; otherwise the built-in plugin runs and the package's says why.
#[test]
fn a_package_plugin_replaces_a_built_in_one_only_when_listed() {
    let packaged = |replaces: &[&str]| {
        let mut source = plugin_in(Layer::Package, "greeter", "print('package')");
        source.replaces = replaces.iter().map(ToString::to_string).collect();
        source
    };
    let builtin = || plugin_in(Layer::Builtin, "greeter", "print('builtin')");

    let mut bench = Bench::new();
    let reports = bench.load(&[builtin(), packaged(&[])]);
    assert_eq!(bench.printed(), ["builtin"]);
    let refused = reports.iter().find(|report| report.layer == Layer::Package).unwrap();
    assert_eq!(refused.outcome, LoadOutcome::NotLoaded(NotLoaded::NotReplacing));
    let status = bench.status("greeter");
    assert_eq!(status.layer, Layer::Builtin);

    let mut bench = Bench::new();
    bench.load(&[builtin(), packaged(&["greeter"])]);
    assert_eq!(bench.printed(), ["package"]);
}

/// A package's plugin does not take a command name a built-in plugin registers unless its
/// package's `replaces` lists that name. A local plugin, the person's own, does.
#[test]
fn a_package_plugin_takes_a_built_in_command_only_when_listed() {
    let registers = |layer: Layer, name: &str, said: &str, replaces: &[&str]| {
        let init = format!(
            "zeno.command('hello', {{ summary = '{said}', run = function() print('{name}') end }})"
        );
        let mut source = plugin_in(layer, name, &init);
        source.replaces = replaces.iter().map(ToString::to_string).collect();
        source
    };
    let owner = |sources: &[PluginSource]| {
        let mut bench = Bench::new();
        bench.load(sources);
        let commands = bench.runtime.commands();
        let [command] = commands.as_slice() else { panic!("{commands:?}") };
        let listed = command.plugin.to_string();
        bench.runtime.run_command(&["hello".to_string()], &Call::from(Caller::Cli));
        assert_eq!(bench.printed(), [listed.as_str()], "the listed plugin is the one that runs");
        listed
    };
    let builtin = registers(Layer::Builtin, "greeter", "built in", &[]);
    assert_eq!(
        owner(&[builtin.clone(), registers(Layer::Package, "widget", "package", &[])]),
        "greeter"
    );
    assert_eq!(
        owner(&[builtin.clone(), registers(Layer::Package, "widget", "package", &["hello"])]),
        "widget"
    );
    assert_eq!(
        owner(&[
            builtin.clone(),
            registers(Layer::Package, "allowed", "package", &["hello"]),
            registers(Layer::Package, "widget", "package", &[]),
        ]),
        "allowed"
    );
    assert_eq!(owner(&[builtin.clone(), registers(Layer::Local, "mine", "local", &[])]), "mine");

    // Turning the built-in plugin off does not hand its command to a package that may not take it.
    let mut bench = Bench::new();
    bench.load(&[builtin, registers(Layer::Package, "widget", "package", &[])]);
    bench.runtime.disable(&PluginId::new("greeter").unwrap());
    assert!(bench.runtime.commands().is_empty(), "{:?}", bench.runtime.commands());
}

/// A built-in plugin that never loaded has registered nothing, so the command names a daemon
/// claims for its built-in plugins stand in for it: a package still needs `replaces` to take one.
#[test]
fn a_claimed_built_in_command_is_kept_from_a_package_when_its_plugin_never_loaded() {
    let init =
        "zeno.command('hello', { summary = 'package', run = function() print('widget') end })";
    let package = plugin_in(Layer::Package, "widget", init);
    let mut bench = Bench::new();
    bench.runtime.leave_turned_off(PluginId::new("greeter").unwrap());
    bench.runtime.claim_builtin_commands([greeters_hello()]);
    bench.load(&[plugin_in(Layer::Builtin, "greeter", ""), package.clone()]);
    assert!(bench.runtime.commands().is_empty(), "{:?}", bench.runtime.commands());

    let mut listed = package;
    listed.replaces = vec!["hello".to_string()];
    let mut bench = Bench::new();
    bench.runtime.claim_builtin_commands([greeters_hello()]);
    bench.load(&[listed]);
    assert_eq!(bench.runtime.commands().len(), 1, "listed in `replaces`, it takes the name");
}

fn greeters_hello() -> (String, PluginId) {
    ("hello".to_string(), PluginId::new("greeter").unwrap())
}

/// A command whose built-in plugin is not running says so and why, whether the plugin was off from
/// the start or ran first, and a name nothing claims is still no command.
#[test]
fn a_built_in_command_says_why_its_plugin_is_not_running() {
    let greeter = plugin_in(
        Layer::Builtin,
        "greeter",
        "zeno.command('hello', { summary = 'hi', run = function() print('hi') end })",
    );
    let id = PluginId::new("greeter").unwrap();
    let run = |bench: &mut Bench, name: &str| {
        bench.runtime.run_command(&[name.to_string()], &Call::from(Caller::Cli))
    };
    let refused = |outcome: &Outcome, why: &str| {
        assert_eq!(outcome.exit, 1, "{outcome:?}");
        for said in ["`zeno hello`", "`greeter` plugin", why] {
            assert!(outcome.stderr.contains(said), "{said}: {outcome:?}");
        }
    };

    let mut off = Bench::new();
    let serde_json::Value::Object(root) = json!({ "enabled": false }) else { unreachable!() };
    let turned_off = PluginSettings { root, ..PluginSettings::default() };
    off.settings.plugins.insert("greeter".to_string(), turned_off);
    off.runtime.claim_builtin_commands([greeters_hello()]);
    off.load(std::slice::from_ref(&greeter));
    refused(&run(&mut off, "hello"), "`enabled = false` under `[plugins.greeter]` in config.toml");
    let unknown = run(&mut off, "helo");
    assert_eq!(unknown.exit, 2);
    assert!(unknown.stderr.contains("zeno has no command `helo`"), "{unknown:?}");

    let mut stopped = Bench::new();
    stopped.load(&[greeter]);
    assert_eq!(run(&mut stopped, "hello").exit, 0);
    stopped.runtime.disable(&id);
    refused(&run(&mut stopped, "hello"), "`zeno plugin enable greeter`");

    let mut failed = Bench::new();
    failed.runtime.claim_builtin_commands([greeters_hello()]);
    failed.load(&[plugin_in(Layer::Builtin, "greeter", "error('no luck')")]);
    refused(&run(&mut failed, "hello"), "no luck");
}

/// `disable --all-user` turns off a user copy that shadowed a built-in plugin, and the built-in
/// one runs in its place; enabling the user copy by name brings it back over the built-in one.
#[test]
fn turning_off_every_user_plugin_brings_back_a_built_in_one_it_shadowed() {
    let mut bench = Bench::new();
    bench.load(&[
        plugin_in(Layer::Builtin, "compaction", "print('built-in')"),
        plugin_in(Layer::Local, "compaction", "print('mine')"),
        plugin("other", "print('other')"),
    ]);
    assert_eq!(bench.printed(), ["mine", "other"]);
    let running = |bench: &Bench| -> Vec<(String, Layer)> {
        bench
            .runtime
            .status()
            .into_iter()
            .filter(|status| status.health == Health::Ok)
            .map(|status| (status.plugin.to_string(), status.layer))
            .collect()
    };

    bench.runtime.disable_all_user();
    assert_eq!(running(&bench), [("compaction".to_string(), Layer::Builtin)]);
    assert_eq!(bench.printed(), ["mine", "other", "built-in"]);

    bench.runtime.enable(&PluginId::new("compaction").unwrap());
    assert_eq!(running(&bench), [("compaction".to_string(), Layer::Local)]);
    assert_eq!(bench.printed(), ["mine", "other", "built-in", "mine"], "other stays off");
}

/// A load replaces what changed and leaves every other plugin running, timers included.
#[test]
fn a_load_leaves_a_plugin_whose_files_did_not_change_running() {
    let mut bench = Bench::new();
    let waits = plugin(
        "waits",
        "print('loaded') \
         zeno.on('pane.opened', function() \
           zeno.after('10s', function() print('fired') end) end)",
    );
    bench.load(std::slice::from_ref(&waits));
    bench.pane("otter");

    bench.load(&[waits.clone(), plugin("other", "print('first')")]);
    bench.load(&[waits.clone(), plugin("other", "print('second')")]);
    bench.load(std::slice::from_ref(&waits));
    bench.advance(Duration::from_secs(10));
    assert_eq!(bench.printed(), ["loaded", "first", "second", "fired"]);
}

/// A plugin left running through a load that changed another is still given its own settings.
#[test]
fn a_load_gives_a_plugin_left_running_its_new_settings() {
    let manifest = "name = \"subject\"\nversion = \"1.0.0\"\napi = \"0.3\"\n\
                    [settings]\nvolume = { type = \"int\", default = 1 }\n";
    let init = "print('loaded') \
                zeno.on('config.changed', function() print(zeno.config.volume) end)";
    let subject = PluginSource::in_memory(manifest, &[("init.lua", init)], Layer::Local).unwrap();
    let mut bench = Bench::new();
    bench.load(std::slice::from_ref(&subject));

    let sources = [subject, plugin("other", "print('other')")];
    bench.runtime.load(&sources, &settings(json!({ "volume": 5 })));
    assert_eq!(bench.printed(), ["loaded", "other", "5"]);
}

#[test]
fn new_limits_load_every_plugin_again() {
    let mut bench = Bench::new();
    let source = [plugin("subject", "print('loaded')")];
    bench.load(&source);
    let roomy =
        Limits { memory_bytes: bench.runtime.limits().memory_bytes * 2, ..Limits::default() };
    bench.runtime.set_limits(roomy);
    bench.load(&source);
    bench.load(&source);
    assert_eq!(bench.printed(), ["loaded", "loaded"]);
}
