use std::time::Duration;

use muster_lua::host::{JsonMap, SpawnExit};
use muster_lua::runtime::{Outcome, Ran};
use muster_lua::testing::{Harness, SpawnFixtureEvent, run_files};

use crate::bench::plugin;

const CALLS: &str = r#"
local state = {}
local handle
muster.action('start', {title = 'Start'}, function()
  local err
  handle, err = muster.spawn({'example'}, {
    match = '^ok',
    coalesce_ms = 20,
    streams = 'both',
    on_lines = function(batch) state[#state + 1] = batch end,
    on_exit = function(result) state[#state + 1] = result end,
  })
  if err then return {json = err} end
end)
muster.action('stop', {title = 'Stop'}, function()
  handle:stop()
  handle:stop()
end)
muster.action('view', {title = 'View'}, function()
  return {json = state}
end)
"#;

fn action(harness: &mut Harness, name: &str) -> Outcome {
    let ran = harness.run_action(name, JsonMap::new(), None).unwrap();
    let Ran::Done(outcome) = ran else { panic!("{ran:?}") };
    assert_eq!(outcome.exit, 0, "{outcome:?}");
    outcome
}

#[test]
fn offline_lua_case_streams_batches_and_flushes_before_exit() {
    let spec = r#"
local t = require('muster.test')
t.case('the fake clock controls process callbacks', function()
  t.spawn_fixture({
    {at = '1ms', stdout = 'skip\n'},
    {at = '2ms', stdout = 'ok one\n'},
    {at = '4ms', stderr = 'ok two\n'},
    {at = '30ms', stderr = 'ok partial'},
    {at = '31ms', exit_code = 7},
  })
  t.run_action('start', {})
  t.advance('21ms')
  t.eq(#t.run_action('view', {}).json, 0)
  t.advance('1ms')
  local batches = t.run_action('view', {}).json
  t.eq(batches, {{lines = {'ok one', 'ok two'}, stream = 'mixed', dropped = 0, truncated = false}})
  t.advance('9ms')
  local result = t.run_action('view', {}).json
  t.eq(result[2], {lines = {'ok partial'}, stream = 'stderr', dropped = 0, truncated = false})
  t.eq(result[3], {exit_code = 7})
end)
"#;
    let report = run_files(&plugin("subject", CALLS), &[("spawn.lua", spec)], "test".into());
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn stop_unload_and_handoff_drop_queued_callbacks() {
    let delay = Duration::from_secs(1);
    let mut harness = Harness::new(&plugin("subject", CALLS)).unwrap();
    for why in ["stopped", "cancelled", "handoff"] {
        harness.expect_spawn(vec![(delay, SpawnFixtureEvent::Exit(SpawnExit::default()))]);
        action(&mut harness, "start");
        let id = harness.spawn_requests().last().unwrap().0;
        match why {
            "stopped" => {
                action(&mut harness, "stop");
            }
            "cancelled" => harness.reload().unwrap(),
            "handoff" => harness.handoff().unwrap(),
            _ => unreachable!(),
        }
        harness.advance(delay);
        assert_eq!(harness.spawn_stops().iter().filter(|stop| stop.0 == id).count(), 1);
        assert_eq!(harness.spawn_stops().last(), Some(&(id, why)));
        assert_eq!(action(&mut harness, "view").json.unwrap(), serde_json::json!({}));
    }
}
