use std::time::Duration;

use muster_lua::Limits;
use muster_lua::host::{Kind, PluginId, PluginStore};
use muster_lua::loader::Layer;
use muster_lua::runtime::{Call, Caller};
use muster_lua::store::MemoryStore;
use serde_json::json;

use crate::bench::{Bench, plugin, plugin_in};

const REMEMBERS: &str = "muster.on('pane.facts', function(ev) \
    muster.pane(ev.pane):store():set('seen', { n = (muster.pane(ev.pane).facts or {}).subagents }) muster.store:set('last', ev.pane) end) \
    muster.on('resync', function() print(table.concat(muster.store:keys(), ','), muster.store:get('last')) end)";

#[test]
fn a_plugin_can_store_readonly_pane_facts_and_pending_arrays() {
    let mut bench = Bench::running(
        r"
muster.on('resync', function()
  local pane = muster.pane('otter')
  assert(not pcall(function() pane.facts.model = 'changed' end))
  muster.store:set('pane', { facts = pane.facts, pending = pane.pending })
  muster.store:set('empty', muster.pane('heron').pending)
end)
",
    );
    bench.pane_like(muster_lua::testing::FixturePane {
        callsign: "otter".into(),
        pending: vec![muster_lua::host::Pending::Compaction],
        facts: serde_json::from_value(json!({ "model": "Opus" })).unwrap(),
        ..Default::default()
    });
    bench.pane("heron");
    bench.tell(Kind::Resync);
    let saved = bench.stored("subject");
    assert_eq!(saved["global"]["pane"]["facts"]["model"], "Opus");
    assert_eq!(saved["global"]["pane"]["pending"], json!(["compaction"]));
    assert_eq!(saved["global"]["empty"], json!([]));
}

#[test]
fn a_dirty_store_is_written_a_second_after_its_first_write() {
    let mut bench = Bench::running(REMEMBERS);
    let subject = PluginId::new("subject").unwrap();
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({ "subagents": 1 }));
    bench.advance(Duration::from_millis(900));
    bench.facts(&otter, json!({ "subagents": 2 }));
    assert_eq!(bench.store.file(&subject), None);
    bench.advance(Duration::from_millis(100));
    let file: serde_json::Value =
        serde_json::from_slice(&bench.store.file(&subject).unwrap()).unwrap();
    assert_eq!(
        file,
        json!({
            "version": 1, "plugin": "subject", "global": { "last": "id-otter" },
            "panes": { "id-otter": { "seen": { "n": 2 } } }, "closed_panes": {},
            "timers": [], "records": [], "banners": {}, "banner_answers": [],
        })
    );
}

#[test]
fn what_a_plugin_stored_is_there_after_a_restart() {
    let mut bench = Bench::running(REMEMBERS);
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));
    bench.runtime.flush();

    let mut restarted = Bench::with(Limits::default(), bench.store.clone());
    restarted.load(&[plugin("subject", REMEMBERS)]);
    restarted.tell(Kind::Resync);
    assert_eq!(restarted.printed(), ["last\tid-otter"]);
}

#[test]
fn a_closed_panes_entries_wait_for_a_reopen_and_go_when_it_is_forgotten() {
    let mut bench = Bench::running(REMEMBERS);
    let otter = bench.pane("otter");
    let heron = bench.pane("heron");
    bench.facts(&otter, json!({ "subagents": 1 }));
    bench.facts(&heron, json!({ "subagents": 2 }));
    bench.close(&otter);
    bench.close(&heron);
    let stored = bench.stored("subject");
    assert_eq!(stored["panes"], json!({}));
    assert_eq!(stored["closed_panes"]["id-otter"], json!({ "seen": { "n": 1 } }));

    bench.host.recorded().world.closed.retain(|closed| closed != "id-otter");
    bench.pane("otter");
    assert_eq!(bench.stored("subject")["panes"]["id-otter"], json!({ "seen": { "n": 1 } }));

    // Heron's `pane.forgotten` was lost, and a resync prunes what it would have.
    bench.host.recorded().world.closed.clear();
    bench.tell(Kind::Resync);
    assert_eq!(bench.stored("subject")["closed_panes"], json!({}));
}

#[test]
fn a_persisted_record_is_published_again_before_the_plugin_runs() {
    let records = "muster.on('resync', function() \
        muster.set_record('wakes', 'w1', { at = 5 }, { durable = true }) \
        muster.set_record('wakes', 'w2', { at = 6 }) end)";
    let mut bench = Bench::running(records);
    bench.tell(Kind::Resync);
    bench.runtime.flush();

    let mut restarted = Bench::with(Limits::default(), bench.store.clone());
    restarted.load(&[plugin("subject", records)]);
    let published = restarted.host.recorded().records.clone();
    assert_eq!(published.len(), 1);
    assert_eq!((published[0].key.as_str(), &published[0].value), ("w1", &json!({ "at": 5 })));
}

#[test]
fn a_schedule_that_cannot_be_saved_has_not_happened() {
    let mut bench = Bench::running(
        "muster.action('later', {}, function() \
           muster.schedule{ key = 'k', after = '1m' } return 'scheduled' end) \
         muster.on('timer', function() print('fired') end)",
    );
    bench.store.fail_saves(true);
    let outcome = bench.runtime.run_action("subject.later", &Call::from(Caller::Cli));
    assert_eq!((outcome.exit, outcome.stderr.as_str()), (1, "could not save the schedule"));
    assert_eq!(bench.logged("plugin.store.write_failed").len(), 1);

    bench.store.fail_saves(false);
    bench.advance(Duration::from_mins(2));
    assert!(bench.printed().is_empty());
    let outcome = bench.runtime.run_action("subject.later", &Call::from(Caller::Cli));
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "scheduled"));
    bench.advance(Duration::from_mins(1));
    assert_eq!(bench.printed(), ["fired"]);
}

#[test]
fn a_quiesced_runtimes_state_loads_in_a_successor() {
    let mut bench = Bench::running(REMEMBERS);
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({ "subagents": 1 }));
    bench.runtime.quiesce();

    let successor = MemoryStore::new();
    successor.import(bench.export()).unwrap();
    let mut after = Bench::with(Limits::default(), successor);
    after.load(&[plugin("subject", REMEMBERS)]);
    assert_eq!(after.stored("subject")["panes"]["id-otter"]["seen"], json!({ "n": 1 }));
}

const COUNTS: &str = "muster.on('pane.facts', function() \
       muster.store:set('n', (muster.store:get('n') or 0) + 1) end) \
     muster.on('resync', function() print(muster.store:get('n')) end)";

#[test]
fn a_reload_while_saves_fail_keeps_what_the_plugin_stored() {
    let mut bench = Bench::running(COUNTS);
    let subject = PluginId::new("subject").unwrap();
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));
    bench.store.fail_saves(true);
    bench.runtime.reload(&subject);
    bench.tell(Kind::Resync);
    assert_eq!(bench.printed(), ["1"]);

    // Replacing the whole set keeps it too, and it reaches the file once the disk is back.
    bench.load(&[plugin("subject", COUNTS)]);
    bench.store.fail_saves(false);
    bench.advance(Duration::from_secs(1));
    let file: serde_json::Value =
        serde_json::from_slice(&bench.store.file(&subject).unwrap()).unwrap();
    assert_eq!(file["global"], json!({ "n": 1 }));
}

#[test]
fn a_record_the_host_refused_is_not_kept() {
    let mut bench = Bench::running(
        "local filled = 0 \
         muster.on('pane.facts', function() \
           for n = filled + 1, filled + 32 do assert(muster.set_record('fill', 'k' .. n, n)) end \
           filled = filled + 32 \
           if filled == 256 then print(muster.set_record('wakes', 'one', 1, { durable = true })) end \
         end)",
    );
    let otter = bench.pane("otter");
    for batch in 0..8 {
        bench.facts(&otter, json!({ "count": batch }));
        bench.advance(Duration::from_secs(2));
    }
    assert_eq!(bench.printed(), ["nil\ttoo_many_records"]);
    assert_eq!(bench.stored("subject")["records"], json!([]));
}

#[test]
fn what_init_stored_is_written_within_the_second() {
    let mut bench = Bench::running("muster.store:set('n', 1)");
    let subject = PluginId::new("subject").unwrap();
    assert_eq!(bench.store.file(&subject), None);
    bench.advance(Duration::from_secs(1));
    assert!(bench.store.file(&subject).is_some());
}

#[test]
fn record_and_event_bursts_are_independent_and_a_refused_write_keeps_its_value() {
    let mut bench = Bench::running(
        "local batch = 0 \
         muster.on('resync', function() \
           batch = batch + 1 \
           if batch == 1 then \
             for n = 1, 40 do assert(muster.set_record('test', 'count', n, { durable = true })) end \
             assert(muster.emit('test', 'published', { count = 40 })) \
           end \
           print(muster.set_record('test', 'count', 41, { durable = true })) \
         end)",
    );
    bench.tell(Kind::Resync);
    assert_eq!(bench.printed(), ["nil\trate_limited"]);
    assert_eq!(bench.host.recorded().records[0].value, json!(40));
    assert_eq!(bench.stored("subject")["records"][0]["value"], json!(40));
    assert_eq!(bench.host.recorded().events.len(), 1);

    bench.advance(Duration::from_millis(50));
    bench.tell(Kind::Resync);
    assert_eq!(bench.printed(), ["nil\trate_limited", "true"]);
    assert_eq!(bench.host.recorded().records[0].value, json!(41));
}

/// What every plugin stores together is capped, and one that loads is held to what the ones left
/// running already store, wherever it comes in their order.
#[test]
fn a_plugin_that_loads_counts_what_the_ones_left_running_store() {
    let fills = "print(select(2, muster.store:set('much', string.rep('x', 250000))))";
    let mut sources: Vec<_> =
        (0..16).map(|at| plugin_in(Layer::Local, &format!("kept{at}"), fills)).collect();
    let mut bench = Bench::new();
    bench.load(&sources);
    assert_eq!(bench.printed(), [""; 16]);

    sources.insert(0, plugin_in(Layer::Builtin, "first", fills));
    bench.load(&sources);
    assert_eq!(bench.printed().last().unwrap(), "store_full");
}
