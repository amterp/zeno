//! Watches: functions the runtime runs whenever something they read may have changed
//! (`docs/contracts.md`, section 5.5).

use muster_lua::host::{Intent, Kind, Observation};
use serde_json::json;

use crate::bench::Bench;
use crate::harness::{SAID, passes};

fn watched(init: &str, case: &str) {
    passes(init, &format!("{SAID}\n{case}"));
}

/// Says each run of a watch over the panes that run `claude`.
const RUNS: &str = "watching = muster.watch_panes({ 'pane.facts' }, { harness = 'claude' },
    function(pane)
      muster.emit('test', 'ran', { pane = pane.callsign, model = pane.facts.model })
    end)";

#[test]
fn a_watch_runs_for_each_pane_it_matches_at_the_load_and_as_each_opens() {
    watched(
        RUNS,
        "t.case('opens', function()
           t.pane{ callsign = 'otter', harness = 'claude' }
           t.pane{ callsign = 'heron', harness = 'codex' }
           t.eq(said(), { { 'ran', { pane = 'otter', model = '' } } })
           t.reload()
           t.eq(said(), { { 'ran', { pane = 'otter', model = '' } } })
         end)",
    );
}

#[test]
fn a_watch_runs_for_the_pane_an_event_of_its_kinds_is_about() {
    watched(
        RUNS,
        "t.case('kinds', function()
           local otter = t.pane{ callsign = 'otter', harness = 'claude' }
           local heron = t.pane{ callsign = 'heron', harness = 'claude' }
           local stoat = t.pane{ callsign = 'stoat', harness = 'codex' }
           said()
           t.facts(heron, { model = 'a' })
           t.facts(stoat, { model = 'a' })
           t.state(otter, 'working')
           t.eq(said(), { { 'ran', { pane = 'heron', model = 'a' } } })
         end)",
    );
}

#[test]
fn a_watch_runs_for_a_pane_that_starts_to_match_and_not_for_one_that_stopped() {
    watched(
        "muster.watch_panes({}, { state = 'idle' }, function(pane)
           muster.emit('test', 'ran', { pane = pane.callsign })
         end)",
        "t.case('matching', function()
           local otter = t.pane{ callsign = 'otter', state = 'working' }
           t.eq(said(), {})
           t.state(otter, 'idle')
           t.eq(said(), { { 'ran', { pane = 'otter' } } })
           t.state(otter, 'working')
           t.state(otter, 'blocked')
           t.eq(said(), {})
         end)",
    );
}

#[test]
fn a_watch_runs_again_when_an_intent_it_called_ends_and_when_its_repeat_is_due() {
    watched(
        "muster.watch_panes({}, {}, function(pane)
           local intent = pane:compact{ operation = 'w' }
           muster.emit('test', 'ran', { submission = intent.submission, outcome = intent.outcome })
         end)",
        "t.case('own intents', function()
           t.pane{ callsign = 'otter' }
           t.finish('w', 'gave_up', 'restarted')
           t.eq(said(), {
             { 'ran', { submission = 1 } },
             { 'ran', { submission = 1, outcome = 'gave_up' } },
           })
           t.advance('4s')
           t.eq(said(), {})
           t.advance('1s')
           t.eq(said(), { { 'ran', { submission = 2 } } })
           t.finish('w', 'done')
           t.eq(said(), { { 'ran', { submission = 2, outcome = 'done' } } })
           t.advance('1h')
           t.eq(said(), {})
         end)",
    );
}

#[test]
fn again_asks_for_one_more_run_at_a_time_and_the_earliest_of_several_is_kept() {
    watched(
        "muster.watch_panes({ 'pane.facts' }, {}, function(pane)
           muster.emit('test', 'ran', { at_ms = muster.now_ms() })
           if pane.facts.model == 'twice' then
             muster.again{ after = '2m' }
             muster.again{ at_ms = muster.now_ms() + 30000 }
           end
         end)",
        "t.case('again', function()
           local otter = t.pane{ callsign = 'otter' }
           local began = t.now_ms()
           t.facts(otter, { model = 'twice' })
           t.advance('29s')
           t.eq(#said(), 2)
           t.advance('1s')
           t.eq(said(), { { 'ran', { at_ms = began + 30000 } } })
           -- Each run starts with nothing asked, and this one asked again.
           t.facts(otter, { model = 'once' })
           said()
           t.advance('1h')
           t.eq(said(), {})
         end)",
    );
}

#[test]
fn a_watch_that_reads_a_parents_helpers_runs_when_a_helper_arrives() {
    watched(
        "muster.watch_panes({}, { helper = false }, function(pane)
           muster.again{ panes = { parent = pane.pane } }
           muster.emit('test', 'ran', {
             pane = pane.callsign, helpers = #muster.panes{ parent = pane.pane },
           })
         end)",
        "t.case('helpers', function()
           local otter = t.pane{ callsign = 'otter' }
           t.eq(said(), { { 'ran', { pane = 'otter', helpers = 0 } } })
           local maple = t.pane{ callsign = 'maple', parent = otter }
           t.eq(said(), { { 'ran', { pane = 'otter', helpers = 1 } } })
           t.facts(maple, { model = 'a' })
           t.eq(said(), { { 'ran', { pane = 'otter', helpers = 1 } } })
           t.close(maple)
           t.eq(said(), { { 'ran', { pane = 'otter', helpers = 0 } } })
         end)",
    );
}

#[test]
fn a_watch_that_reads_another_pane_runs_when_that_pane_changes() {
    watched(
        "muster.watch_panes({}, { helper = true }, function(pane)
           muster.again{ pane = pane.parent }
           muster.emit('test', 'ran', { pane = pane.callsign })
         end)",
        "t.case('another pane', function()
           local otter = t.pane{ callsign = 'otter' }
           local heron = t.pane{ callsign = 'heron' }
           t.pane{ callsign = 'maple', parent = otter }
           said()
           t.facts(heron, { model = 'a' })
           t.eq(said(), {})
           t.facts(otter, { model = 'a' })
           t.eq(said(), { { 'ran', { pane = 'maple' } } })
         end)",
    );
}

#[test]
fn one_run_may_ask_for_sixteen_panes_and_four_filters() {
    watched(
        "muster.watch_panes({}, {}, function(pane)
           for at = 1, 16 do muster.again{ pane = 'p' .. at } end
           local panes, why = pcall(muster.again, { pane = 'p17' })
           for at = 1, 4 do muster.again{ panes = { parent = 'p' .. at } } end
           local filters, which = pcall(muster.again, { panes = { parent = 'p5' } })
           muster.emit('test', 'ran', { panes = panes, why = why, filters = filters, which = which })
         end)
         muster.on('pane.facts', function() muster.emit('test', 'outside', { pcall(muster.again, { after = '1s' }) }) end)",
        "t.case('limits', function()
           local otter = t.pane{ callsign = 'otter' }
           local ran = said()[1][2]
           t.eq(ran.panes, false)
           assert(ran.why:find('16 other panes', 1, true), ran.why)
           t.eq(ran.filters, false)
           assert(ran.which:find('4 filters', 1, true), ran.which)
           t.facts(otter, { model = 'a' })
           local outside = said()[1][2]
           t.eq(outside[1], false)
           assert(outside[2]:find('inside a watch', 1, true), outside[2])
         end)",
    );
}

#[test]
fn a_watch_with_no_pane_runs_at_the_load_for_its_kinds_and_when_told_to() {
    watched(
        "local all = muster.watch({ 'pane.state' }, function()
           muster.emit('test', 'ran', { panes = #muster.panes() })
         end)
         muster.on('pane.facts', function() all:run() end)",
        "t.case('no pane', function()
           t.eq(said()[1], { 'ran', { panes = 0 } })
           local otter = t.pane{ callsign = 'otter' }
           t.eq(said(), {})
           t.state(otter, 'idle')
           t.eq(said(), { { 'ran', { panes = 1 } } })
           t.facts(otter, { model = 'a' })
           t.eq(said(), { { 'ran', { panes = 1 } } })
         end)",
    );
}

#[test]
fn a_watch_does_not_run_for_a_pane_the_plugin_is_turned_off_for() {
    watched(
        RUNS,
        "t.case('turned off', function()
           local otter = t.pane{ callsign = 'otter', harness = 'claude' }
           said()
           t.pane_config(otter, { enabled = false })
           t.facts(otter, { model = 'a' })
           t.eq(said(), {})
           t.pane_config(otter, { enabled = true })
           t.eq(said(), { { 'ran', { pane = 'otter', model = 'a' } } })
         end)",
    );
}

#[test]
fn a_watch_that_fails_is_stopped_as_a_listener_is_and_listed_with_them() {
    let mut bench =
        Bench::running("muster.watch_panes({ 'pane.facts' }, {}, function() error('no') end)");
    let otter = bench.pane("otter");
    for _ in 0..10 {
        bench.facts(&otter, json!({}));
    }
    let status = bench.status("subject");
    assert_eq!(status.listeners.len(), 1);
    assert_eq!(status.disabled.len(), 1, "{status:?}");
    assert_eq!(status.disabled[0].handler, status.listeners[0].handler);
}

const ACTS: &str = "muster.watch_panes({ 'pane.facts' }, {}, function(pane) \
     print('ran', pane.callsign, pane.facts.model) \
     pane:compact{ operation = 'c:' .. pane.pane } end) \
   muster.on('pane.facts', function(ev) print('heard', ev.pane) end)";

fn asked(bench: &Bench) -> Vec<Intent> {
    bench.host.recorded().submissions.iter().map(|submission| submission.intent.clone()).collect()
}

#[test]
fn what_one_change_produced_runs_each_listener_and_then_the_watch_once() {
    let mut bench = Bench::running(ACTS);
    let otter = bench.pane("otter");
    let heard = bench.printed().len();
    let facts = |model: &str| {
        Observation::about(Kind::PaneFacts, &otter.project().unwrap(), 0)
            .with("changed", json!([model]))
    };
    bench.runtime.deliver_batch(vec![facts("a"), facts("b")]);
    assert_eq!(
        bench.printed()[heard..],
        ["heard\tid-otter", "heard\tid-otter", "ran\totter\t"],
        "{:?}",
        bench.logged("plugin.handler.error")
    );
}

#[test]
fn observations_from_one_batch_run_the_watch_once() {
    let mut bench = Bench::running(ACTS);
    let otter = bench.pane("otter");
    let heard = bench.printed().len();
    let observation = Observation::about(Kind::PaneFacts, &otter.project().unwrap(), 0)
        .with("changed", json!(["model"]));
    let first = Observation { batch_id: 7, ..observation.clone() };
    let second = Observation { batch_id: 8, ..observation };
    bench.runtime.deliver_all(vec![first.clone(), first, second]);
    let ran = |line: &&String| line.starts_with("ran");
    assert_eq!(bench.printed()[heard..].iter().filter(ran).count(), 2);
}

#[test]
fn two_runtimes_fed_the_same_events_make_the_same_calls_in_the_same_order() {
    let feed = |bench: &mut Bench| {
        let panes: Vec<_> = ["stoat", "otter", "heron"].map(|name| bench.pane(name)).into();
        for pane in panes.iter().rev() {
            bench.facts(pane, json!({}));
        }
        let all = panes
            .iter()
            .map(|pane| Observation::about(Kind::PaneFacts, &pane.project().unwrap(), 0));
        bench
            .runtime
            .deliver_batch(all.map(|facts| facts.with("changed", json!(["model"]))).collect());
        bench.finish(2, muster_verbs::Ending::gave_up(muster_verbs::Reason::Restarted));
        bench.advance(std::time::Duration::from_secs(5));
    };
    let (mut first, mut second) = (Bench::running(ACTS), Bench::running(ACTS));
    feed(&mut first);
    feed(&mut second);
    assert_eq!(asked(&first), asked(&second));
    assert_eq!(first.printed(), second.printed());
    assert_eq!(asked(&first).len(), 4, "three panes, and the repeat of the one that gave up");
}

#[test]
fn a_watch_waits_for_settings_resolved_for_a_newly_mirrored_pane() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use muster_lua::host::{PanePlacement, PluginSettings, Settings};
    use muster_lua::testing::FixturePane;

    let mut bench = Bench::new();
    let mut settings =
        Settings { pane_placements: Some(Arc::new(BTreeMap::new())), ..Settings::default() };
    let pane = bench.pane_like(FixturePane {
        callsign: "otter".into(),
        owned: false,
        harness: Some("claude".into()),
        directory: "/work".into(),
        ..FixturePane::default()
    });
    bench.runtime.load(
        &[crate::bench::plugin(
            "subject",
            "muster.watch_panes({}, {}, function(pane) print(pane.directory) end)",
        )],
        &settings,
    );
    assert!(bench.printed().is_empty(), "the load's settings predate the mirrored pane");

    settings.pane_placements = Some(Arc::new(BTreeMap::from([(
        pane.id.clone(),
        PanePlacement { pane: pane.id.clone(), harness: pane.harness, directory: pane.directory },
    )])));
    settings.plugins.insert(
        "subject".into(),
        PluginSettings {
            panes: BTreeMap::from([(
                pane.id,
                json!({ "enabled": false }).as_object().unwrap().clone(),
            )]),
            ..PluginSettings::default()
        },
    );
    bench.runtime.configure(&settings);
    assert!(bench.printed().is_empty());

    settings.plugins.clear();
    bench.runtime.configure(&settings);
    assert_eq!(bench.printed(), ["/work"]);
}
