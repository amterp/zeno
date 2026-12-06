//! The test library's own promises: a case runs against a loaded plugin, and a fixture shows
//! the plugin what a daemon would.

use muster_lua::loader::{Layer, PluginSource};
use muster_lua::testing;

fn run(api: &str, init: &str, cases: &str) -> testing::Report {
    let manifest = format!("name = \"subject\"\nversion = \"1.0.0\"\napi = \"{api}\"\n");
    let tests = format!("local t = require('muster.test')\n{cases}");
    let source = PluginSource::in_memory(
        &manifest,
        &[("init.lua", init), ("tests/cases.lua", &tests)],
        Layer::Local,
    )
    .unwrap();
    testing::run(&source)
}

fn passes(init: &str, cases: &str) {
    let report = run("0.2", init, cases);
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_case_fails_when_the_plugin_was_not_loaded() {
    let report = run("0.3", "", "t.case('quiet', function() t.pane{} t.expect_no_intent() end)");
    assert!(!report.passed());
    assert!(
        report.render().contains("the plugin was not loaded: needs_api"),
        "{}",
        report.render()
    );
}

#[test]
fn a_read_is_delivered_after_the_holding_it_changed() {
    passes(
        "muster.on('msg.read', function() muster.emit('test', 'saw', { first = muster.holding()[1].first }) end)",
        "t.case('read', function()
           t.pane{ callsign = 'otter' }
           local group = t.group{ members = { 'otter' } }
           t.post{ group = group.id, from = 'heron', body = 'one' }
           t.post{ group = group.id, from = 'heron', body = 'two' }
           t.holding('otter', group, { first = 1 })
           t.read('otter', group, 1)
           t.eq(t.emitted(), { { namespace = 'test', name = 'saw', payload = { first = 2 } } })
         end)",
    );
}

#[test]
fn a_state_set_to_what_it_already_is_tells_the_plugin_nothing() {
    passes(
        "muster.on('pane.state', function(ev) muster.emit('test', 'state', { to = ev.to }) end)",
        "t.case('state', function()
           local otter = t.pane{ callsign = 'otter' }
           t.state(otter, 'working')
           t.state(otter, 'working')
           t.state(otter, 'working', 'screen')
           t.eq(#t.emitted(), 2)
         end)",
    );
}

const REMEMBERS: &str = "muster.on('pane.opened', function(ev)
    muster.store:set('opened', (muster.store:get('opened') or 0) + 1)
    local pane = muster.pane(ev.pane)
    pane:decorate('mark', { badge = 'new' })
    pane:set_record('seen', 'kept', { n = 1 }, { persist = true })
    pane:set_record('seen', 'passing', { n = 1 })
  end)
  muster.action('opened', { title = 'Opened' }, function() return tostring(muster.store:get('opened')) end)";

#[test]
fn a_handoff_carries_what_a_failed_save_left_in_memory() {
    passes(
        REMEMBERS,
        "t.case('handoff', function()
           t.fail_saves(true)
           t.pane{ callsign = 'otter' }
           t.handoff()
           t.eq(t.run_action('opened').stdout, '1')
         end)",
    );
}

#[test]
fn a_restart_keeps_only_the_records_the_plugin_asked_to_keep() {
    passes(
        REMEMBERS,
        "t.case('restart', function()
           local otter = t.pane{ callsign = 'otter' }
           t.eq(#t.decorations(otter), 1)
           t.eq(#t.records(), 2)
           t.restart()
           t.eq(t.decorations(otter), {})
           local records = t.records()
           t.eq(#records, 1)
           t.eq(records[1].key, 'kept')
         end)",
    );
}
