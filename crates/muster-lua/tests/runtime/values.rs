//! A value a plugin hands over comes back the same, whichever way it went out of Lua: an array
//! stays an array, a null keeps its place, and a number keeps its kind.

use std::time::Duration;

use muster_lua::Limits;
use muster_lua::host::{Json, Kind, PluginSettings};
use muster_lua::loader::PluginSource;
use muster_verbs::Ending;
use serde_json::json;

use crate::bench::{Bench, plugin};

const VALUES: &str = "local values = { none = muster.array{}, one = { 1 }, empty = {}, \
    gap = { 1, muster.null, 3 }, least = math.mininteger, most = math.maxinteger, whole = 1.0 } ";

fn expected() -> Json {
    json!({
        "none": [], "one": [1], "empty": {}, "gap": [1, null, 3],
        "least": i64::MIN, "most": i64::MAX, "whole": 1.0,
    })
}

/// `init` with the values to hand over, and a `keep` that checks a value read back, then stores
/// it.
fn source(init: &str) -> String {
    format!(
        "{VALUES}
         local function keep(key, read)
           assert(#read.none == 0 and #read.gap == 3)
           assert(read.gap[2] == muster.null and read.gap[3] == 3)
           assert(math.type(read.most) == 'integer' and read.most == math.maxinteger)
           assert(math.type(read.least) == 'integer' and read.least == math.mininteger)
           assert(math.type(read.whole) == 'float')
           muster.store:set(key, read)
         end
         {init}"
    )
}

#[test]
fn values_come_back_from_the_store_as_they_went_in() {
    let mut bench = Bench::running(&source("muster.store:set('first', values)"));
    assert_eq!(bench.stored("subject")["global"]["first"], expected());

    bench.crash();
    bench.load(&[plugin("subject", &source("keep('again', muster.store:get('first'))"))]);
    assert_eq!(bench.stored("subject")["global"]["again"], expected());
}

#[test]
fn values_come_back_from_a_durable_record_as_they_went_in() {
    let init = source(
        "muster.on('resync', function() muster.set_record('values', 'all', values, { durable = true }) end)",
    );
    let mut bench = Bench::running(&init);
    bench.tell(Kind::Resync);
    assert_eq!(bench.host.recorded().records[0].value, expected());
    bench.runtime.flush();

    let mut restarted = Bench::with(Limits::default(), bench.store.clone());
    restarted.load(&[plugin("subject", &init)]);
    assert_eq!(restarted.host.recorded().records[0].value, expected());
}

#[test]
fn values_reach_another_plugin_in_an_event_as_they_were_sent() {
    let mut bench = Bench::new();
    bench.load(&[
        plugin(
            "sender",
            &source("muster.on('resync', function() muster.emit('values', 'all', values) end)"),
        ),
        plugin(
            "subject",
            &source(
                "muster.on('plugin.sender.values.all', function(ev) keep('event', ev.value) end)",
            ),
        ),
    ]);
    bench.tell(Kind::Resync);
    assert_eq!(bench.host.recorded().events[0]["value"], expected());
    assert_eq!(bench.stored("subject")["global"]["event"], expected());
}

#[test]
fn values_come_back_with_an_operation_and_its_ending_as_they_were_given() {
    let mut bench = Bench::running(&source(
        "muster.on('pane.opened', function(ev)
           assert(muster.pane(ev.pane):clear{ operation = 'clear', data = values })
           keep('asked', muster.intent('clear').data)
         end)
         muster.on('intent.ended', function(ev) keep('ended', ev.data) end)",
    ));
    bench.pane("otter");
    let submission = bench.host.recorded().submissions[0].id;
    bench.finish(submission, Ending::done());
    let stored = bench.stored("subject");
    assert_eq!(
        (&stored["global"]["asked"], &stored["global"]["ended"]),
        (&expected(), &expected())
    );
}

#[test]
fn values_come_back_with_a_durable_timer_as_they_were_given() {
    let init = source(
        "muster.on('resync', function() muster.schedule{ key = 'k', after = '5s', data = values } end)
         muster.on('timer', function(ev) keep('timer', ev.data) end)",
    );
    let mut bench = Bench::running(&init);
    bench.tell(Kind::Resync);
    bench.crash();
    bench.load(&[plugin("subject", &init)]);
    bench.advance(Duration::from_secs(5));
    assert_eq!(bench.stored("subject")["global"]["timer"], expected());
}

#[test]
fn a_plugin_reads_its_settings_as_they_were_given() {
    let init = source("muster.on('resync', function() keep('setting', muster.config.values) end)");
    let user = PluginSource::user(&[("init.lua", &init)]).unwrap();
    let mut bench = Bench::new();
    let mut given = PluginSettings::default();
    given.root.insert("values".to_string(), expected());
    bench.settings.plugins.insert("user".to_string(), given);
    bench.load(&[user]);
    bench.tell(Kind::Resync);
    assert_eq!(bench.stored("user")["global"]["setting"], expected());
}
