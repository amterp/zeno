use std::collections::BTreeMap;

use muster_lua::host::{JsonMap, Kind, Observation, PluginSettings, Settings, Subject};
use muster_lua::loader::Layer;
use muster_lua::runtime::LoadOutcome;
use muster_lua::testing::FixturePane as Pane;
use serde_json::json;

use crate::bench::{Bench, plugin, plugin_in};

#[test]
fn pane_lifecycle_reads_open_reopenable_and_unknown_panes_by_id() {
    let mut bench = Bench::running(
        "muster.on('resync', function()\n\
             print(muster.pane.lifecycle('id-local'), muster.pane.lifecycle('id-linked'))\n\
         end)",
    );
    bench.pane("local");
    let linked =
        bench.pane_like(Pane { callsign: "linked".into(), owned: false, ..Pane::default() });
    bench.tell(Kind::Resync);
    bench.close(&linked);
    bench.tell(Kind::Resync);
    bench.forget(&linked);
    bench.tell(Kind::Resync);
    assert_eq!(bench.printed(), ["open\topen", "open\tclosed", "open\tunknown"]);
}

#[test]
fn listeners_run_in_layering_order_then_in_the_order_they_registered() {
    let mut bench = Bench::new();
    let says = |word: &str| {
        format!(
            "muster.on('resync', function() print('{word} 1') end) \
             muster.on('resync', function() print('{word} 2') end)"
        )
    };
    bench.load(&[
        plugin_in(Layer::User, "zed", &says("user")),
        plugin_in(Layer::Local, "local", &says("local")),
        plugin_in(Layer::Builtin, "builtin", &says("builtin")),
        plugin_in(Layer::Package, "package", &says("package")),
    ]);
    bench.tell(Kind::Resync);
    assert_eq!(
        bench.printed(),
        [
            "builtin 1",
            "builtin 2",
            "package 1",
            "package 2",
            "local 1",
            "local 2",
            "user 1",
            "user 2"
        ]
    );
}

#[test]
fn a_listener_hears_only_what_its_filters_let_through() {
    let mut bench = Bench::running(
        "local function says(word) return function(ev) print(word .. ' ' .. (ev.pane or ev.group)) end end \
         muster.on('pane.opened', says('local')) \
         muster.on('pane.opened', { scope = 'all' }, says('all')) \
         muster.on('pane.opened', { pane = 'otter' }, says('otter')) \
         muster.on('pane.opened', { harness = 'codex', scope = 'all' }, says('codex')) \
         muster.on('pane.*', says('any pane event')) \
         muster.on('msg.posted', { group = 'g1' }, says('group'))",
    );
    bench.pane("otter");
    bench.pane_like(Pane {
        callsign: "heron".into(),
        harness: Some("codex".into()),
        owned: false,
        ..Pane::default()
    });
    for group in ["g1", "g2"] {
        bench.runtime.deliver(Observation::new(Kind::MsgPosted, Subject::Group(group.into()), 0));
    }
    assert_eq!(
        bench.printed(),
        [
            "local id-otter",
            "all id-otter",
            "otter id-otter",
            "any pane event id-otter",
            "all id-heron",
            "codex id-heron",
            "group g1",
        ]
    );
}

#[test]
fn an_event_has_its_own_fields_and_the_pane_has_its_session_and_context() {
    let mut bench = Bench::running(
        "muster.on('pane.facts', function(ev) \
           assert(ev.owned == nil and ev.session == nil and ev.context_generation == nil) \
           assert(ev.rev == nil and ev.facts == nil) \
           local pane = muster.pane(ev.pane) \
           print(ev.kind, ev.pane, ev.changed[1], pane.session, pane.context_generation, math.floor(pane.facts.context_used), ev.at_ms) \
         end)",
    );
    let otter = bench.pane_like(Pane {
        callsign: "otter".into(),
        session: Some("s1".into()),
        context_generation: 3,
        ..Pane::default()
    });
    bench.facts(&otter, json!({ "context_used": 42 }));
    assert_eq!(
        bench.printed(),
        [format!("pane.facts\tid-otter\tcontext_used\ts1\t3\t42\t{}", bench.now_ms())]
    );
}

#[test]
fn local_facts_listeners_and_watches_read_each_report_after_two_are_queued() {
    let mut bench = Bench::running(
        "local function report(from, pane) \n\
           print(from, math.floor(pane.facts.context_used), pane.compacting_itself) \n\
         end \n\
         muster.on('pane.facts', function(ev) report('listener', muster.pane(ev.pane)) end) \n\
         muster.watch_panes('pane.facts', { owned = true }, function(pane) report('watch', pane) end)",
    );
    let mut pane = bench.pane_like(Pane {
        callsign: "otter".into(),
        facts: JsonMap::from_iter([("context_used".into(), 70.into())]),
        ..Pane::default()
    });
    let before = pane.project().unwrap().record;
    pane.facts.insert("context_used".into(), 30.into());
    let below = pane.project().unwrap().record;
    pane.facts.insert("context_used".into(), 61.into());
    pane.compacting_itself = true;
    let above = pane.project().unwrap().record;
    bench.host.recorded().world.panes[0] = pane;

    let observations = [(1, &before, &below), (2, &below, &above)]
        .into_iter()
        .flat_map(|(batch_id, before, after)| {
            muster_lua::pane_events::changed(before, after, true, bench.now_ms()).into_iter().map(
                move |mut event| {
                    event.batch_id = batch_id;
                    event
                },
            )
        })
        .collect();
    bench.runtime.deliver_all(observations);
    assert_eq!(
        bench.printed(),
        [
            "watch\t70\tfalse",
            "listener\t30\tfalse",
            "watch\t30\tfalse",
            "listener\t61\ttrue",
            "watch\t61\ttrue",
        ]
    );
}

#[test]
fn a_local_facts_listener_keeps_current_scope_and_reopen_identity() {
    let mut bench = Bench::running(
        "muster.on('pane.facts', { harness = 'claude' }, function() print('claude') end)\n\
         muster.on('pane.facts', function(ev) \
           print(math.floor(muster.pane(ev.pane).facts.context_used)) \
         end)",
    );
    let pane = bench.pane_like(Pane {
        callsign: "otter".into(),
        harness: Some("claude".into()),
        facts: JsonMap::from_iter([("context_used".into(), 70.into())]),
        ..Pane::default()
    });
    let before = pane.project().unwrap().record;
    let mut reported = pane.clone();
    reported.facts.insert("context_used".into(), 30.into());
    let after = reported.project().unwrap().record;
    let changed = muster_lua::pane_events::changed(&before, &after, true, bench.now_ms());

    let mut moved = pane.clone();
    moved.harness = Some("codex".into());
    bench.host.recorded().world.panes[0] = moved;
    bench.runtime.deliver_batch(changed.clone());
    assert_eq!(bench.printed(), ["70"]);

    let mut reopened = pane;
    reopened.kind_fields.insert("reopened_after".into(), 1.into());
    assert_eq!(reopened.project().unwrap().record.reopened_after, Some(1));
    bench.host.recorded().world.panes[0] = reopened;
    bench.runtime.deliver_batch(changed);
    assert_eq!(bench.printed(), ["70", "claude", "70"]);
}

#[test]
fn a_linked_pane_batch_reads_its_record_after_the_mirror_advances() {
    let mut bench = Bench::running(
        "local function report(ev) \n\
           local pane = muster.pane(ev.pane) \n\
           local listed = muster.panes{ owned = false }[1] \n\
           print(ev.kind, pane.facts.model, listed.facts.model) \n\
         end \n\
         muster.on({'pane.session', 'pane.facts'}, { scope = 'all' }, report) \n\
         muster.on('pane.facts', function() print('local listener') end) \n\
         muster.watch_panes('pane.facts', { owned = false }, function(pane) \n\
           print('watch', pane.facts.model, muster.pane(pane.pane).facts.model) \n\
         end) \n\
         muster.on('person.reach', function() print('person', muster.pane('otter').facts.model) end)",
    );
    let mut pane = bench.pane_like(Pane {
        callsign: "otter".into(),
        machine: "far".into(),
        owned: false,
        facts: JsonMap::from_iter([("model".into(), "initial".into())]),
        ..Pane::default()
    });
    let initial = pane.project().unwrap();
    pane.facts.insert("model".into(), "first".into());
    pane.session = Some("first".into());
    let mut first = pane.project().unwrap();
    first.machine = "previous-link-name".into();
    pane.facts.insert("model".into(), "second".into());
    pane.session = Some("second".into());
    let second = pane.project().unwrap();
    bench.host.recorded().world.panes[0] = pane;

    let observations = [(1, initial, first.clone()), (2, first, second)]
        .into_iter()
        .flat_map(|(batch_id, before, after)| {
            muster_lua::pane_events::linked_change(Some(&before.record), after, bench.now_ms())
                .into_iter()
                .map(move |mut event| {
                    event.batch_id = batch_id;
                    event
                })
        })
        .collect();
    bench.runtime.deliver_all(observations);
    bench.tell(Kind::PersonReach);
    assert_eq!(
        bench.printed(),
        [
            "watch\tinitial\tinitial",
            "pane.session\tfirst\tfirst",
            "pane.facts\tfirst\tfirst",
            "watch\tfirst\tfirst",
            "pane.session\tsecond\tsecond",
            "pane.facts\tsecond\tsecond",
            "watch\tsecond\tsecond",
            "person\tsecond",
        ]
    );
}

#[test]
fn a_kind_nobody_sends_is_refused_when_the_plugin_loads() {
    let mut bench = Bench::new();
    for wrong in
        ["pane.exploded", "pane.lifecycle", "helpers.refresh", "pain.*", "plugin.other", "*"]
    {
        let reports = bench.load(&[plugin("subject", &format!("muster.on('{wrong}', print)"))]);
        let LoadOutcome::Failed { error } = &reports[0].outcome else {
            panic!("{wrong}: {reports:?}")
        };
        assert!(error.contains(wrong) && error.contains("pane.opened"), "{error}");
    }
}

#[test]
fn a_plugin_event_emitted_for_a_linked_pane_matches_its_batchs_harness() {
    let mut bench = Bench::new();
    bench.load(&[
        plugin(
            "emitter",
            "muster.on('pane.facts', { scope = 'all' }, function(ev) \
               muster.pane(ev.pane):emit('test', 'changed', {}) \
             end)",
        ),
        plugin(
            "reader",
            "muster.on('plugin.emitter.test.changed', { scope = 'all', harness = 'claude' }, \
                function(ev) print('claude', muster.pane(ev.pane).harness) end) \
             muster.on('plugin.emitter.test.changed', { scope = 'all', harness = 'codex' }, \
                function(ev) print('codex', muster.pane(ev.pane).harness) end)",
        ),
    ]);
    let mut pane = bench.pane_like(Pane {
        callsign: "otter".into(),
        machine: "far".into(),
        owned: false,
        harness: Some("claude".into()),
        ..Pane::default()
    });
    let before = pane.project().unwrap();
    pane.facts.insert("model".into(), "first".into());
    let accepted = pane.project().unwrap();
    pane.harness = Some("codex".into());
    bench.host.recorded().world.panes[0] = pane;
    bench.runtime.deliver_batch(muster_lua::pane_events::linked_change(
        Some(&before.record),
        accepted,
        bench.now_ms(),
    ));
    assert_eq!(bench.printed(), ["claude\tclaude"]);
}

#[test]
fn the_runtime_says_which_kinds_its_listeners_want() {
    let mut bench = Bench::running(
        "muster.on('pane.facts', print) muster.on('msg.*', print) muster.on('plugin.a.test.b', print)",
    );
    let wanted = bench.runtime.wanted();
    for (kind, wants) in [
        (Kind::PaneFacts, true),
        (Kind::MsgPosted, true),
        (Kind::MsgHolding, true),
        (Kind::Plugin, true),
        (Kind::PaneState, false),
        (Kind::Timer, false),
    ] {
        assert_eq!(wanted.wants(kind), wants, "{kind:?}");
    }
    bench.load(&[]);
    assert!(bench.runtime.wanted().is_empty());
}

#[test]
fn what_arrives_while_quiesced_is_delivered_in_order_on_resume() {
    let mut bench =
        Bench::running("muster.on({'msg.read', 'msg.posted'}, function(ev) print(ev.group) end)");
    let event = |kind, group: &str| Observation::new(kind, Subject::Group(group.into()), 0);
    bench.runtime.quiesce();
    bench.runtime.deliver(event(Kind::MsgRead, "first"));
    bench.runtime.deliver(event(Kind::MsgPosted, "second"));
    assert!(bench.printed().is_empty());
    assert_eq!(bench.runtime.run_timers(), None);
    bench.runtime.resume();
    bench.runtime.deliver(event(Kind::MsgRead, "third"));
    assert_eq!(bench.printed(), ["first", "second", "third"]);
}

#[test]
fn an_emitted_event_reaches_the_other_plugins_after_the_handler_returns() {
    let mut bench = Bench::new();
    bench.load(&[
        plugin(
            "asker",
            "muster.on('resync', function() muster.emit('test', 'ping', { n = 1 }) print('asked') end) \
             muster.on('plugin.asker.test.ping', function() print('heard my own') end) \
             muster.on('plugin.answerer.test.pong', function(ev) print('answered ' .. ev.value.n) end)",
        ),
        plugin(
            "answerer",
            "muster.on('plugin.asker.*', function(ev) print(ev.kind) muster.emit('test', 'pong', { n = ev.value.n + 1 }) end)",
        ),
    ]);
    bench.tell(Kind::Resync);
    assert_eq!(bench.printed(), ["asked", "plugin.asker.test.ping", "answered 2"]);
    assert_eq!(bench.host.recorded().events.len(), 2);
}

#[test]
fn a_pane_event_preserves_its_pane_and_the_kinds_of_its_values() {
    let mut bench = Bench::new();
    bench.load(&[
        plugin(
            "sender",
            r"
muster.on('pane.facts', function(ev)
  muster.pane(ev.pane):emit('test', 'changed', {
    count = 9007199254740993, ratio = 1.0, values = { muster.null, muster.array{} },
  })
end)
",
        ),
        plugin(
            "receiver",
            r"
muster.on('plugin.sender.test.changed', function(ev)
  assert(ev.at_ms == muster.now_ms())
  assert(ev.plugin == 'sender' and ev.namespace == 'test' and ev.name == 'changed')
  assert(math.type(ev.value.count) == 'integer' and ev.value.count == 9007199254740993)
  assert(math.type(ev.value.ratio) == 'float' and ev.value.ratio == 1.0)
  assert(#ev.value.values == 2 and ev.value.values[1] == muster.null)
  muster.store:set('received', ev.value)
  assert(muster.store:set('empty', muster.null))
  assert(muster.store:get('empty') == muster.null)
  print(ev.pane)
end)
",
        ),
    ]);
    let pane = bench.pane("otter");
    bench.facts(&pane, json!({"changed": true}));
    assert_eq!(bench.printed(), [pane.id]);
    let saved = bench.stored("receiver");
    assert_eq!(saved["global"].get("empty"), Some(&serde_json::Value::Null));
    assert_eq!(
        saved["global"]["received"],
        json!({
            "count": 9_007_199_254_740_993_i64,
            "ratio": 1.0,
            "values": [null, []],
        })
    );
}

#[test]
fn two_plugins_that_answer_each_other_forever_are_cut_off() {
    let mut bench = Bench::new();
    bench.load(&[
        plugin("ping", "muster.on('resync', function() muster.emit('test', 'go') end) muster.on('plugin.pong.test.go', function() muster.emit('test', 'go') end)"),
        plugin("pong", "muster.on('plugin.ping.test.go', function() muster.emit('test', 'go') end)"),
    ]);
    bench.tell(Kind::Resync);
    assert_eq!(bench.host.recorded().events.len(), 80, "each plugin uses one burst");
}

#[test]
fn a_pane_the_plugin_is_turned_off_for_is_not_delivered() {
    let mut bench = Bench::new();
    let otter = bench.pane("otter");
    let heron = bench.pane("heron");
    let mut settings = Settings::default();
    settings.plugins.insert(
        "subject".into(),
        PluginSettings {
            panes: [(otter.id.clone(), json!({ "enabled": false }).as_object().unwrap().clone())]
                .into(),
            ..PluginSettings::default()
        },
    );
    bench.runtime.load(
        &[plugin("subject", "muster.on('pane.facts', function(ev) print(ev.pane) end)")],
        &settings,
    );
    bench.facts(&otter, json!({}));
    bench.facts(&heron, json!({}));
    assert_eq!(bench.printed(), ["id-heron"]);
}

#[test]
fn a_plugin_that_listens_for_its_settings_changing_is_told_and_not_reloaded() {
    let listens =
        "print('loaded') muster.on('config.changed', function() print(muster.config.enabled) end)";
    let mut bench = Bench::running(listens);
    let mut settings = Settings::default();
    settings.plugins.insert(
        "subject".into(),
        PluginSettings {
            root: json!({ "enabled": true }).as_object().unwrap().clone(),
            ..PluginSettings::default()
        },
    );
    bench.runtime.configure(&settings);
    bench.runtime.configure(&settings);
    assert_eq!(bench.printed(), ["loaded", "true"]);

    let mut bench = Bench::running("print('loaded')");
    bench.runtime.configure(&settings);
    assert_eq!(bench.printed(), ["loaded", "loaded"]);
}

#[test]
fn the_runtime_asks_for_the_pane_events_it_acts_on_itself() {
    let bench = Bench::running("muster.on('timer', function() end)");
    let wanted = bench.runtime.wanted();
    for kind in [Kind::PaneOpened, Kind::PaneClosed, Kind::PaneForgotten, Kind::Resync] {
        assert!(wanted.wants(kind), "{kind:?}");
    }
    assert!(!wanted.wants(Kind::PaneFacts));
}

#[test]
fn a_targeted_ending_waits_for_its_linked_pane_to_be_enabled() {
    let mut bench = Bench::new();
    let linked =
        bench.pane_like(Pane { callsign: "heron".into(), owned: false, ..Pane::default() });
    let id = crate::bench::local("subject");
    let mut settings = Settings::default();
    settings.plugins.insert(
        id.name.to_string(),
        PluginSettings {
            panes: [(linked.id.clone(), json!({ "enabled": false }).as_object().unwrap().clone())]
                .into(),
            ..PluginSettings::default()
        },
    );
    bench.runtime.load(
        &[plugin(
            id.name.as_str(),
            "muster.on('intent.ended', function(ev) print(ev.operation, ev.pane) end) \
             muster.on('intent.ended', { scope = 'all' }, function(ev) print(ev.outcome) end) \
             muster.watch('intent.ended', function() print('watch') end)",
        )],
        &settings,
    );
    let ended = Observation::about(Kind::IntentEnded, &linked.project().unwrap(), bench.now_ms())
        .only_for(&id)
        .with("operation", "one")
        .with("outcome", "done");
    bench.runtime.deliver(ended);
    assert_eq!(bench.printed(), ["watch", "watch"]);
    bench.runtime.configure(&settings);
    assert_eq!(bench.printed(), ["watch", "watch"]);
    bench.runtime.configure(&Settings::default());
    assert_eq!(bench.printed(), ["watch", "watch", "watch", "one\tid-heron", "done"]);
    bench.runtime.configure(&Settings::default());
    assert_eq!(bench.printed(), ["watch", "watch", "watch", "one\tid-heron", "done"]);
}

#[test]
fn the_old_helpers_refresh_hook_is_absent_even_in_the_builtin_layer() {
    for layer in [Layer::Local, Layer::Builtin] {
        let mut bench = Bench::new();
        let reports =
            bench.load(&[plugin_in(layer, "helpers", "assert(muster._on_helpers_refresh == nil)")]);
        assert!(matches!(reports[0].outcome, LoadOutcome::Loaded { .. }), "{reports:?}");
    }
}

#[test]
fn a_linked_close_uses_its_last_placement_after_the_mirror_has_forgotten_it() {
    let mut bench = Bench::new();
    bench.load(&[
        plugin(
            "subject",
            "muster.on('pane.closed', { scope = 'all' }, function() print('subject') end)",
        ),
        plugin(
            "sentinel",
            "muster.on('pane.closed', { scope = 'all' }, function() print('sentinel') end)",
        ),
    ]);
    let pane = bench.pane_like(Pane {
        callsign: "otter".into(),
        owned: false,
        harness: Some("claude".into()),
        directory: "/old".into(),
        ..Pane::default()
    });
    bench.host.recorded().linked_settings.insert(
        (Some("claude".into()), "/old".into()),
        BTreeMap::from([(
            "subject".into(),
            JsonMap::from_iter([("enabled".into(), false.into())]),
        )]),
    );
    bench.close(&pane);
    assert_eq!(bench.printed(), ["sentinel"]);
}

#[test]
fn a_linked_close_matches_the_pane_that_closed_even_after_it_reopens() {
    let mut bench = Bench::running(
        "muster.on('pane.closed', { scope = 'all', harness = 'claude' }, function() print('claude') end)\n\
         muster.on('pane.closed', { scope = 'all', harness = 'codex' }, function() print('codex') end)\n\
         muster.on('pane.closed', { scope = 'all', pane = 'otter' }, function() print('otter') end)\n\
         muster.on('pane.closed', { scope = 'all', pane = 'heron' }, function() print('heron') end)\n\
         muster.on('pane.closed', { scope = 'all' }, function(ev) print(ev.last.callsign, muster.pane(ev.pane)) end)",
    );
    let pane = bench.pane_like(Pane {
        callsign: "otter".into(),
        owned: false,
        harness: Some("claude".into()),
        directory: "/old".into(),
        ..Pane::default()
    });
    let closed =
        muster_lua::pane_events::linked_close(pane.project().unwrap(), bench.now_ms(), None, None);
    let reopened = Pane {
        callsign: "heron".into(),
        harness: Some("codex".into()),
        directory: "/new".into(),
        ..pane
    };
    let pane_id = reopened.id.clone();
    bench.host.recorded().world.panes[0] = reopened;
    bench.host.recorded().linked_settings.insert(
        (Some("claude".into()), "/old".into()),
        BTreeMap::from([("subject".into(), JsonMap::from_iter([("enabled".into(), true.into())]))]),
    );
    bench.runtime.configure(&Settings {
        plugins: BTreeMap::from([(
            "subject".into(),
            PluginSettings {
                panes: BTreeMap::from([(
                    pane_id,
                    JsonMap::from_iter([("enabled".into(), false.into())]),
                )]),
                ..PluginSettings::default()
            },
        )]),
        ..Settings::default()
    });
    bench.runtime.deliver(closed);
    assert_eq!(bench.printed(), ["claude", "otter", "otter\tnil"]);
}

#[test]
fn a_linked_close_keeps_only_enablement_from_an_omitted_replacement() {
    let mut bench = Bench::new();
    let source = plugin_in(
        Layer::Builtin,
        "subject",
        "muster.on('pane.closed', { scope = 'all' }, function(ev) print(ev.last.callsign) end)",
    );
    let mut settings = Settings::default();
    settings.keep_only_enablement("subject");
    bench.runtime.load(&[source], &settings);
    let pane = bench.pane_like(Pane {
        callsign: "otter".into(),
        machine: "far".into(),
        owned: false,
        harness: Some("claude".into()),
        directory: "/src".into(),
        ..Pane::default()
    });
    let closed =
        muster_lua::pane_events::linked_close(pane.project().unwrap(), bench.now_ms(), None, None);
    bench.host.recorded().world.panes.clear();
    for enabled in [false, true] {
        bench.host.recorded().linked_settings.insert(
            (Some("claude".into()), "/src".into()),
            BTreeMap::from([(
                "subject".into(),
                JsonMap::from_iter([
                    ("enabled".into(), enabled.into()),
                    ("replacement_only".into(), 7.into()),
                ]),
            )]),
        );
        bench.runtime.deliver(closed.clone());
    }
    assert_eq!(bench.printed(), ["otter"]);
}

#[test]
fn a_queued_linked_pane_uses_settings_for_its_published_placement() {
    use std::sync::Arc;

    use muster_lua::host::PanePlacement;
    use muster_lua::loader::PluginSource;

    let mut bench = Bench::new();
    let live = bench.pane_like(Pane {
        callsign: "otter".into(),
        machine: "far".into(),
        owned: false,
        harness: Some("codex".into()),
        directory: "/live".into(),
        facts: JsonMap::from_iter([("model".into(), "live".into())]),
        ..Pane::default()
    });
    let code = r"
local function show(tag, pane)
  print(tag, pane.facts.model, pane:config().label, pane:config().enabled)
end
muster.on('pane.facts', { scope = 'all', harness = 'claude' }, function(ev)
  show('listener', muster.pane(ev.pane))
end)
muster.watch_panes('pane.facts', { owned = false }, function(pane) show('watch', pane) end)
muster.on('person.reach', function() show('person', muster.pane('otter')) end)
";
    let manifest = "name = \"subject\"\nversion = \"1.0.0\"\napi = \"0.3\"\n\
                    [settings.label]\ntype = \"string\"\ndefault = \"root\"\n";
    let source = PluginSource::in_memory(manifest, &[("init.lua", code)], Layer::Local).unwrap();
    let scoped = |label: &str, enabled| {
        JsonMap::from_iter([
            ("label".into(), label.into()),
            ("enabled".into(), serde_json::Value::Bool(enabled)),
        ])
    };
    let settings = Settings {
        pane_placements: Some(Arc::new(BTreeMap::from([(
            live.id.clone(),
            PanePlacement::from(&live.project().unwrap().record),
        )]))),
        plugins: BTreeMap::from([(
            "subject".into(),
            PluginSettings {
                panes: BTreeMap::from([(live.id.clone(), scoped("current scope", false))]),
                ..PluginSettings::default()
            },
        )]),
        ..Settings::default()
    };
    bench.runtime.load(&[source], &settings);
    assert!(bench.loaded("subject"));
    assert!(bench.printed().is_empty());

    for (directory, label, enabled) in
        [("/ignored", "ignored scope", false), ("/accepted", "accepted scope", true)]
    {
        let mut earlier =
            Pane { harness: Some("claude".into()), directory: directory.into(), ..live.clone() };
        let before = earlier.project().unwrap();
        earlier.facts.insert("model".into(), directory.into());
        let after = earlier.project().unwrap();
        bench.host.recorded().linked_settings.insert(
            (earlier.harness, earlier.directory),
            BTreeMap::from([("subject".into(), scoped(label, enabled))]),
        );
        bench.runtime.deliver_batch(muster_lua::pane_events::linked_change(
            Some(&before.record),
            after,
            bench.now_ms(),
        ));
    }
    bench.tell(Kind::PersonReach);
    assert_eq!(
        bench.printed(),
        [
            "listener\t/accepted\taccepted scope\ttrue",
            "watch\t/accepted\taccepted scope\ttrue",
            "person\tlive\tcurrent scope\tfalse",
        ]
    );
}
