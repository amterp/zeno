use std::time::Duration;

use serde_json::json;
use zeno_lua::host::Kind;
use zeno_lua::runtime::LoadOutcome;

use crate::bench::{Bench, plugin};

const SECOND: Duration = Duration::from_secs(1);

#[test]
fn a_duration_without_a_unit_is_refused() {
    let mut bench = Bench::new();
    for wrong in ["zeno.every(5, print)", "zeno.after('5', print)", "zeno.every('0s', print)"] {
        let reports = bench.load(&[plugin("subject", wrong)]);
        assert!(matches!(reports[0].outcome, LoadOutcome::Failed { .. }), "{wrong}");
    }
    let LoadOutcome::Failed { error } =
        &bench.load(&[plugin("subject", "zeno.every(5, print)")])[0].outcome
    else {
        panic!("it loaded")
    };
    assert!(error.contains("a bare number does not say whether it means seconds"), "{error}");
}

#[test]
fn timers_that_come_due_in_one_advance_run_in_the_order_they_came_due() {
    let mut bench = Bench::running(
        "zeno.after('3s', function() print('after 3s at ' .. os.time() % 60) end) \
         zeno.after('1s', function() print('after 1s at ' .. os.time() % 60) end) \
         zeno.every('2s', function() print('every 2s at ' .. os.time() % 60) end) \
         local cancelled = zeno.after('1s', function() print('never') end) \
         cancelled.cancel()",
    );
    bench.advance(4 * SECOND);
    assert_eq!(
        bench.printed(),
        ["after 1s at 1", "every 2s at 2", "after 3s at 3", "every 2s at 4"]
    );
}

#[test]
fn a_repeating_timer_that_was_missed_runs_once_and_not_in_a_burst() {
    let mut bench = Bench::running("zeno.every('1s', function() print('tick') end)");
    bench.clock.advance(10 * SECOND);
    bench.advance(Duration::ZERO);
    assert_eq!(bench.printed(), ["tick"]);
    bench.advance(SECOND);
    assert_eq!(bench.printed(), ["tick", "tick"]);
}

#[test]
fn a_durable_timer_fires_once_with_how_late_it_is() {
    let mut bench = Bench::running(
        "zeno.on('resync', function() \
           assert(zeno.schedule{ key = 'wake', after = '10s', data = { prompt = 'go' } }) \
           print(#zeno.scheduled()) end) \
         zeno.on('timer', function(ev) \
           print(ev.key, ev.data.prompt, ev.late_ms, ev.attempt, #zeno.scheduled()) end)",
    );
    bench.tell(Kind::Resync);
    assert_eq!(bench.stored("subject")["timers"][0]["key"], "wake");
    bench.clock.advance(12 * SECOND);
    bench.advance(Duration::ZERO);
    bench.advance(60 * SECOND);
    assert_eq!(bench.printed(), ["1", "wake\tgo\t2000\t1\t1"]);
    assert_eq!(bench.stored("subject")["timers"], json!([]));
}

#[test]
fn a_handler_that_schedules_its_own_key_again_keeps_the_new_entry() {
    let mut bench = Bench::running(
        "zeno.schedule{ key = 'daily', after = '1s', data = { n = 1 } } \
         zeno.on('timer', function(ev) \
           print(ev.data.n) \
           if ev.data.n < 3 then zeno.schedule{ key = 'daily', after = '1s', data = { n = ev.data.n + 1 } } end \
         end)",
    );
    bench.advance(10 * SECOND);
    assert_eq!(bench.printed(), ["1", "2", "3"]);
    assert_eq!(bench.stored("subject")["timers"], json!([]));
}

#[test]
fn a_durable_timer_whose_handler_fails_is_tried_three_more_times_then_dropped() {
    let mut bench = Bench::running(
        "zeno.schedule{ key = 'doomed', after = '1s' } \
         zeno.on('timer', function(ev) print(ev.attempt .. ' at ' .. (zeno.now_ms() // 1000) % 1000) error('no') end)",
    );
    let start = (bench.now_ms() / 1000) % 1000;
    bench.advance(200 * SECOND);
    let at = |seconds: u64| (start + seconds) % 1000;
    assert_eq!(
        bench.printed(),
        [
            format!("1 at {}", at(1)),
            format!("2 at {}", at(2)),
            format!("3 at {}", at(12)),
            format!("4 at {}", at(72))
        ]
    );
    let dropped = &bench.logged("plugin.timer.dropped")[0];
    assert_eq!((dropped["key"].as_str(), dropped["attempts"].as_str()), ("doomed", "4"));
    assert_eq!(bench.stored("subject")["timers"], json!([]));
}

#[test]
fn a_durable_timer_that_succeeds_on_a_retry_is_done() {
    let mut bench = Bench::running(
        "zeno.schedule{ key = 'flaky', after = '1s' } \
         zeno.on('timer', function(ev) print(ev.attempt) if ev.attempt == 1 then error('once') end end)",
    );
    bench.advance(200 * SECOND);
    assert_eq!(bench.printed(), ["1", "2"]);
    assert!(bench.logged("plugin.timer.dropped").is_empty());
}

#[test]
fn a_panes_timer_waits_while_the_pane_is_closed_and_goes_when_it_is_unknown() {
    let mut bench = Bench::running(
        "zeno.on('pane.opened', function(ev) \
           if #zeno.scheduled() == 0 then zeno.schedule{ key = ev.pane, after = '5s', pane = ev.pane } end end) \
         zeno.on('timer', function(ev) print(ev.pane, ev.late_ms) end)",
    );
    let otter = bench.pane("otter");
    bench.close(&otter);
    bench.advance(30 * SECOND);
    assert!(bench.printed().is_empty());

    bench.host.recorded().world.closed.clear();
    bench.pane("otter");
    bench.advance(Duration::ZERO);
    assert_eq!(bench.printed(), ["id-otter\t25000"]);

    let mut bench = Bench::running(
        "zeno.schedule{ key = 'k', after = '5s', pane = 'never-existed' } zeno.on('timer', print)",
    );
    bench.advance(30 * SECOND);
    assert!(bench.printed().is_empty());
    assert_eq!(bench.stored("subject")["timers"], json!([]));
}

#[test]
fn a_repeat_missed_by_exactly_one_period_runs_once() {
    let mut bench = Bench::running("zeno.every('1s', function() print('tick') end)");
    bench.clock.advance(2 * SECOND);
    bench.advance(Duration::ZERO);
    assert_eq!(bench.printed(), ["tick"]);
}

#[test]
fn timers_overdue_together_run_in_the_order_they_came_due() {
    let mut bench = Bench::running(
        "zeno.after('3s', function() print('later') end) \
         zeno.after('1s', function() print('earlier') end)",
    );
    bench.clock.advance(5 * SECOND);
    bench.advance(Duration::ZERO);
    assert_eq!(bench.printed(), ["earlier", "later"]);
}

const RETRIED: &str = "zeno.on('resync', function() \
       assert(zeno.schedule{ key = 'k', after = '10s', pane = zeno.store:get('pane') }) end) \
     zeno.on('timer', function(ev) \
       print(ev.key .. ' attempt ' .. ev.attempt .. ' at ' .. os.time() % 60) \
       if not zeno.store:get('replaced') then error('boom') end end) \
     zeno.on('pane.facts', function() \
       zeno.store:set('replaced', true) \
       assert(zeno.schedule{ key = 'k', after = '20s' }) end)";

#[test]
fn a_timer_that_replaces_a_failed_one_does_not_inherit_its_retry() {
    let mut bench = Bench::running(RETRIED);
    let otter = bench.pane("otter");
    bench.tell(Kind::Resync);
    bench.advance(10 * SECOND);
    bench.facts(&otter, json!({}));
    bench.advance(19 * SECOND);
    assert_eq!(bench.printed(), ["k attempt 1 at 10"]);
    bench.advance(SECOND);
    assert_eq!(bench.printed(), ["k attempt 1 at 10", "k attempt 1 at 30"]);
}

#[test]
fn a_timer_that_replaces_one_waiting_on_a_closed_pane_does_not_wait() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev) \
           assert(zeno.schedule{ key = 'k', after = '10s', pane = ev.pane }) end) \
         zeno.on('resync', function() assert(zeno.schedule{ key = 'k', after = '5s' }) end) \
         zeno.on('timer', function(ev) print(ev.key .. ' at ' .. os.time() % 60) end)",
    );
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));
    bench.close(&otter);
    bench.advance(15 * SECOND);
    assert_eq!(bench.printed(), [] as [&str; 0]);
    bench.tell(Kind::Resync);
    bench.advance(5 * SECOND);
    assert_eq!(bench.printed(), ["k at 20"]);
}

#[test]
fn a_timer_set_for_a_time_runs_then_and_each_timer_can_be_cancelled() {
    crate::harness::passes(
        "local function say(what) return function() zeno.emit('test', what, {}) end end
         zeno.at(zeno.now_ms() + 30000, say('at'))
         zeno.at(zeno.now_ms() - 1000, say('past'))
         zeno.at(zeno.now_ms() + 10000, say('cancelled at')):cancel()
         zeno.after('10s', say('cancelled after')).cancel()
         local every = zeno.every('20s', say('every'))
         zeno.on('pane.opened', function() every:cancel() end)",
        "t.case('timers', function()
           local function said()
             local names = {}
             for _, event in ipairs(t.emitted()) do names[#names + 1] = event.name end
             return names
           end
           t.advance('30s')
           t.eq(said(), { 'past', 'every', 'at' })
           t.pane{ callsign = 'otter' }
           t.advance('1h')
           t.eq(said(), { 'past', 'every', 'at' })
         end)",
    );
}
