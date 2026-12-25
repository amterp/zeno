use std::time::Duration;

use zeno_lua::host::{JsonMap, SpawnExit};
use zeno_lua::runtime::{Outcome, Ran};
use zeno_lua::testing::{Harness, SpawnFixtureEvent, run_files};

use crate::bench::plugin;

const CALLS: &str = r"
local state = {}
local handle
zeno.action('start', {title = 'Start'}, function()
  local err
  handle, err = zeno.spawn({'example'}, {
    match = '^ok',
    coalesce_ms = 20,
    streams = 'both',
    on_lines = function(batch) state[#state + 1] = batch end,
    on_exit = function(result) state[#state + 1] = result end,
  })
  if err then return {json = err} end
end)
zeno.action('stop', {title = 'Stop'}, function()
  handle:stop()
  handle:stop()
end)
zeno.action('view', {title = 'View'}, function()
  return {json = state}
end)
";

fn action(harness: &mut Harness, name: &str) -> Outcome {
    let ran = harness.run_action(name, JsonMap::new(), None, None).unwrap();
    let Ran::Done(outcome) = ran else { panic!("{ran:?}") };
    assert_eq!(outcome.exit, 0, "{outcome:?}");
    outcome
}

#[test]
fn offline_lua_case_streams_batches_and_flushes_before_exit() {
    let spec = r"
local t = require('zeno.test')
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
";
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

#[test]
fn offline_lua_case_watches_pid_identity_exit_and_stop() {
    let main = r"
local observed = {}
zeno.action('watch', {title = 'Watch', args = {
  pid = {type = 'int'}, expected = {type = 'int'}, stop = {type = 'bool', default = false}
}}, function(ctx)
  local handle, info = zeno.proc.watch_pid(ctx.args.pid, {
    expected_start_time_ns = ctx.args.expected,
    on_exit = function(exit) observed[#observed + 1] = exit end,
  })
  assert(handle, info.reason)
  if ctx.args.stop then handle:stop() end
  return {json = info}
end)
zeno.action('observed', {title = 'Observed'}, function() return {json = observed} end)
";
    let spec = r"
local t = require('zeno.test')
t.case('process watches use fake OS identities', function()
  t.pid_fixture(10, 42, '5ms')
  t.eq(t.run_action('watch', {pid = 10, expected = 41}).json, {pid = 10, start_time_ns = 42})
  t.eq(t.run_action('watch', {pid = 11, expected = 1}).json, {pid = 11})
  t.run_action('watch', {pid = 10, expected = 42, stop = true})
  t.run_action('watch', {pid = 10, expected = 42})
  local read = function() return t.run_action('observed', {}).json end
  t.eq(read(), {
    {pid = 10, already_gone = true, reason = 'pid_reused'},
    {pid = 11, already_gone = true, reason = 'gone'},
  })
  t.advance('5ms')
  t.eq(read()[3], {pid = 10, already_gone = false})
  t.eq(#read(), 3)
end)
";
    let report = run_files(&plugin("subject", main), &[("watch.lua", spec)], "test".into());
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn spawn_counts_delivered_and_dropped_lines_and_logs_without_output() {
    use zeno_lua::host::OutputStream;
    use zeno_lua::runtime::{Call, Caller};

    let mut bench =
        crate::bench::Bench::running(&CALLS.replace("coalesce_ms = 20,", "max_batch_bytes = 8,"));
    let exit = SpawnExit { exit_code: Some(7), ..SpawnExit::default() };
    let call = Call::from(Caller::Api);
    bench.host.expect_spawn(vec![
        (
            Duration::ZERO,
            SpawnFixtureEvent::Output(OutputStream::Stdout, b"ok kept\nok lost\n".to_vec()),
        ),
        (Duration::ZERO, SpawnFixtureEvent::Exit(exit)),
    ]);
    bench.runtime.start_action("subject.start", &call);
    assert_eq!(bench.status("subject").spawn_active, 1);
    while let Some(event) = bench.host.take_process() {
        bench.runtime.process_event(event);
    }
    let status = bench.status("subject");
    assert_eq!((status.spawn_active, status.spawn_total), (0, 1));
    assert_eq!((status.spawn_lines_delivered, status.spawn_lines_dropped), (1, 1));
    let started = &bench.logged("plugin.spawn.started")[0];
    let exited = &bench.logged("plugin.spawn.exited")[0];
    assert_eq!(started["spawn_id"], exited["spawn_id"]);
    assert_eq!(exited["exit_code"], "7");
    assert!(!format!("{started:?}{exited:?}").contains("ok kept"));

    bench.host.expect_spawn(Vec::new());
    bench.runtime.start_action("subject.start", &call);
    bench.runtime.start_action("subject.stop", &call);
    assert_eq!(bench.status("subject").spawn_total, 2);
    assert_eq!(bench.status("subject").spawn_active, 0);
    assert_eq!(bench.logged("plugin.spawn.stopped")[0]["reason"], "stopped");
}

#[test]
fn spawn_callback_hears_a_failed_handoff_and_pid_exits_wait_for_resume() {
    use zeno_lua::runtime::{Call, Caller};

    let main = format!(
        "{CALLS}\nzeno.action('pid-watch', {{title = 'Watch'}}, function()\n       assert(zeno.proc.watch_pid(123, {{on_exit = function() print('pid exited') end}}))\nend)"
    );
    let mut bench = crate::bench::Bench::running(&main);
    let delay = Duration::from_millis(5);
    bench.host.expect_spawn(Vec::new());
    bench.host.fixture_pid(123, 42, Some(delay));
    let call = Call::from(Caller::Api);
    bench.runtime.start_action("subject.start", &call);
    bench.runtime.start_action("subject.pid-watch", &call);
    bench.runtime.quiesce();
    bench.clock.advance(delay);
    let event = bench.host.take_process().expect("a PID exit during handoff");
    bench.runtime.process_event(event);
    assert!(bench.printed().is_empty());

    bench.runtime.resume();
    assert_eq!(bench.printed(), ["pid exited"]);
    let Ran::Done(result) = bench.runtime.start_action("subject.view", &call) else {
        panic!("the view action did not finish");
    };
    assert_eq!(result.json.unwrap(), serde_json::json!([{"reason": "handoff"}]));
}

#[test]
fn a_spawn_that_could_not_start_tells_its_callback_why_and_the_log_only_that_it_failed() {
    use zeno_lua::runtime::{Call, Caller};

    let mut bench = crate::bench::Bench::running(CALLS);
    let error = "could not start `example`: no directory on PATH holds it. PATH is /private/bin";
    let exit =
        SpawnExit { reason: Some("error"), error: Some(error.into()), ..SpawnExit::default() };
    bench.host.expect_spawn(vec![(Duration::ZERO, SpawnFixtureEvent::Exit(exit))]);
    let call = Call::from(Caller::Api);
    bench.runtime.start_action("subject.start", &call);
    while let Some(event) = bench.host.take_process() {
        bench.runtime.process_event(event);
    }
    let viewed = bench.runtime.run_action("subject.view", &call);
    let told = &viewed.json.expect("the callback's results")[0];
    assert_eq!((told["reason"].as_str(), told["error"].as_str()), (Some("error"), Some(error)));
    let exited = &bench.logged("plugin.spawn.exited")[0];
    assert_eq!(exited["reason"], "error");
    assert!(!exited.contains_key("error"), "{exited:?}");
}
