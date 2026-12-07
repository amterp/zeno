//! How the runtime paces a plugin's calls: what it remembers of each operation, when a repeat
//! submits the next try, and what a reload, a restart and `forget` do to that
//! (`docs/contracts.md`, sections 5.4 and 5.13).

use serde_json::json;

use crate::bench::Bench;
use crate::harness::{SAID, passes};

/// Calls `compact` for each `pane.facts`, with what the facts name, and says what came back.
const PACED: &str = "muster.on('pane.facts', { scope = 'all' }, function(ev)
    local pane = muster.pane(ev.pane)
    local model = pane.facts.model
    if model == 'forget' then return pane:forget('c') end
    if model == 'cancel' then return pane:cancel('c') end
    if model == 'read' then
      local known = pane:intent('c')
      return muster.emit('test', 'read', known and
        { submission = known.submission, outcome = known.outcome, attempt = known.attempt } or {})
    end
    local opts = { operation = model ~= '' and model or 'c' }
    if model == 'flat' then opts.retry_after = '30s' end
    if model == 'never' then opts.retry_after = false end
    if model == 'data' then opts.data = { crossing = 3 } end
    if model == 'big' then opts.data = { text = string.rep('x', 4096) } end
    local ok, intent = pcall(pane.compact, pane, opts)
    if not ok then return muster.emit('test', 'raised', { why = tostring(intent) }) end
    muster.emit('test', 'called', {
      submission = intent.submission, outcome = intent.outcome, reason = intent.reason,
      already = intent.already, attempt = intent.attempt, retry_at_ms = intent.retry_at_ms,
      data = intent.data,
    })
  end)
  muster.on('intent.ended', function(ev)
    muster.emit('test', 'ended', {
      submission = ev.submission, outcome = ev.outcome, reason = ev.reason,
      attempt = ev.attempt, retry_at_ms = ev.retry_at_ms, data = ev.data,
    })
  end)";

fn paced(case: &str) {
    passes(PACED, &format!("{SAID}\n{case}"));
}

#[test]
fn a_repeat_waits_five_seconds_and_twice_as_long_after_each_ending_in_a_row() {
    paced(
        "t.case('backoff', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.finish('c', 'gave_up', 'restarted')
           local first = t.now_ms() + 5000
           t.facts(otter, {})
           t.eq(said(), {
             { 'called', { submission = 1, attempt = 0 } },
             { 'ended', { submission = 1, outcome = 'gave_up', reason = 'restarted', attempt = 1,
                          retry_at_ms = first } },
             { 'called', { submission = 1, outcome = 'gave_up', reason = 'restarted', attempt = 1,
                           retry_at_ms = first } },
           })
           t.advance('4999ms')
           t.facts(otter, {})
           t.eq(#t.intents(), 1, 'the repeat submits nothing before its time')
           t.advance('1ms')
           said()
           t.facts(otter, {})
           t.eq(said(), { { 'called', { submission = 2, attempt = 1 } } })
           t.finish('c', 'gave_up', 'restarted')
           t.eq(said(), { { 'ended', { submission = 2, outcome = 'gave_up', reason = 'restarted',
                                       attempt = 2, retry_at_ms = t.now_ms() + 10000 } } })
           t.advance('10s')
           t.facts(otter, {})
           t.finish('c', 'done')
           t.facts(otter, {})
           t.eq(said(), {
             { 'called', { submission = 3, attempt = 2 } },
             { 'ended', { submission = 3, outcome = 'done', attempt = 0 } },
             { 'called', { submission = 3, outcome = 'done', already = true, attempt = 0 } },
           })
         end)",
    );
}

#[test]
fn a_guard_that_fails_is_paced_and_counts_toward_no_attempt() {
    paced(
        "t.case('guard', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.finish('c', 'refused', { guard = 'session' })
           t.eq(said()[2], { 'ended', { submission = 1, outcome = 'refused', reason = 'guard',
                                        attempt = 0, retry_at_ms = t.now_ms() + 5000 } })
         end)",
    );
}

#[test]
fn a_call_refused_at_the_call_and_made_in_a_loop_reaches_the_daemon_once_in_each_wait() {
    paced(
        "t.case('refused at the call', function()
           local otter = t.pane{ callsign = 'otter' }
           t.refuse('queue_full')
           for _ = 1, 20 do t.facts(otter, {}) end
           t.eq(t.calls(), 1)
           t.eq(said()[20], { 'called', { outcome = 'refused', reason = 'queue_full', attempt = 0,
                                          retry_at_ms = t.now_ms() + 5000 } })
           t.advance('5s')
           for _ = 1, 20 do t.facts(otter, {}) end
           t.eq(t.calls(), 2)
           t.eq(said()[20].retry_at_ms, nil)
           t.refuse(nil)
           t.advance('10s')
           said()
           t.facts(otter, {})
           t.eq(said(), { { 'called', { submission = 1, attempt = 0 } } })
           t.eq(t.calls(), 3)
         end)",
    );
}

#[test]
fn a_rate_limited_call_waits_a_minute_whatever_the_call_asked() {
    paced(
        "t.case('rate limited', function()
           local otter = t.pane{ callsign = 'otter' }
           t.refuse('rate_limited')
           t.facts(otter, { model = 'flat' })
           t.eq(said(), { { 'called', { outcome = 'refused', reason = 'rate_limited', attempt = 0,
                                        retry_at_ms = t.now_ms() + 60000 } } })
         end)",
    );
}

#[test]
fn a_call_says_how_long_a_repeat_waits_or_that_none_follows() {
    paced(
        "t.case('retry_after', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'flat' })
           t.finish('flat', 'gave_up', 'restarted')
           t.advance('29s')
           t.facts(otter, { model = 'flat' })
           t.eq(t.calls(), 1)
           t.advance('1s')
           t.facts(otter, { model = 'flat' })
           t.eq(t.calls(), 2)

           t.facts(otter, { model = 'never' })
           t.finish('never', 'gave_up', 'restarted')
           t.advance('24h')
           said()
           t.facts(otter, { model = 'never' })
           t.eq(said(), { { 'called', { submission = 3, outcome = 'gave_up', reason = 'restarted',
                                        attempt = 1 } } })
           t.eq(t.calls(), 3)
         end)",
    );
}

#[test]
fn a_cancel_reaches_the_daemon_after_an_unanswered_try() {
    paced(
        "t.case('cancel an unanswered try', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.expect_intent{ intent = 'compact', operation = 'c' }
           t.advance('10m')
           t.eq(said()[2][2].reason, 'no_answer')
           t.facts(otter, { model = 'cancel' })
           t.expect_cancel('c')
           t.expect_no_intent()
         end)",
    );
}

#[test]
fn a_cancel_reaches_the_daemon_after_a_refused_call_follows_no_answer() {
    paced(
        "t.case('cancel after no_answer then refused call', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.expect_intent{ intent = 'compact', operation = 'c' }
           t.advance('10m')
           t.eq(said()[2][2].reason, 'no_answer')
           t.advance('5s')
           t.refuse('rate_limited')
           t.facts(otter, {})
           t.eq(said()[1][2].reason, 'rate_limited')
           t.facts(otter, { model = 'cancel' })
           t.expect_cancel('c')
           t.expect_no_intent()
         end)",
    );
}

#[test]
fn a_cancelled_try_may_be_repeated_at_once() {
    paced(
        "t.case('cancelled', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.finish('c', 'cancelled')
           t.facts(otter, {})
           t.eq(said()[3], { 'called', { submission = 2, attempt = 1 } })
         end)",
    );
}

#[test]
fn data_comes_back_with_the_intent_and_its_ending_and_is_held_to_four_kibibytes() {
    paced(
        "t.case('data', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, { model = 'data' })
           t.finish('data', 'done')
           t.facts(otter, { model = 'data' })
           t.eq(said(), {
             { 'called', { submission = 1, attempt = 0, data = { crossing = 3 } } },
             { 'ended', { submission = 1, outcome = 'done', attempt = 0, data = { crossing = 3 } } },
             { 'called', { submission = 1, outcome = 'done', already = true, attempt = 0,
                           data = { crossing = 3 } } },
           })
           t.facts(otter, { model = 'big' })
           local raised = said()[1]
           t.eq(raised[1], 'raised')
           assert(raised[2].why:find('at most 4096', 1, true), raised[2].why)
           t.eq(t.calls(), 1)
         end)",
    );
}

#[test]
fn forgetting_an_operation_lets_the_same_name_act_again() {
    paced(
        "t.case('forget', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.finish('c', 'done')
           t.facts(otter, {})
           t.facts(otter, { model = 'read' })
           t.facts(otter, { model = 'forget' })
           t.facts(otter, { model = 'read' })
           t.facts(otter, { model = 'c' })
           t.eq(said(), {
             { 'called', { submission = 1, attempt = 0 } },
             { 'ended', { submission = 1, outcome = 'done', attempt = 0 } },
             { 'called', { submission = 1, outcome = 'done', already = true, attempt = 0 } },
             { 'read', { submission = 1, outcome = 'done', attempt = 0 } },
             { 'read', {} },
             { 'called', { submission = 2, attempt = 0 } },
           })
           t.eq(t.calls(), 2)
         end)",
    );
}

#[test]
fn forgetting_an_operation_in_flight_takes_its_try_back() {
    paced(
        "t.case('forget in flight', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.facts(otter, { model = 'forget' })
           t.facts(otter, { model = 'c' })
           t.eq(#t.intents(), 2)
           -- The ending of the try that was forgotten is another use's, and tells nothing of this one.
           t.facts(otter, { model = 'read' })
           local all = said()
           t.eq(all[#all], { 'read', { submission = 2, attempt = 0 } })
         end)",
    );
}

#[test]
fn a_reload_with_a_try_in_flight_submits_nothing_and_hears_its_ending_once() {
    paced(
        "t.case('reload', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.reload()
           t.facts(otter, {})
           t.eq(#t.intents(), 1)
           t.eq(t.calls(), 1)
           t.finish('c', 'done')
           t.eq(said(), {
             { 'called', { submission = 1, attempt = 0 } },
             { 'called', { submission = 1, attempt = 0 } },
             { 'ended', { submission = 1, outcome = 'done', attempt = 0 } },
           })
         end)",
    );
}

#[test]
fn a_restart_remembers_what_was_done_and_asks_the_daemon_nothing() {
    paced(
        "t.case('restart', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.finish('c', 'done')
           t.restart()
           said()
           t.facts(otter, {})
           t.eq(said(), { { 'called', { submission = 1, outcome = 'done', already = true,
                                        attempt = 0 } } })
           t.eq(t.calls(), 1)
         end)",
    );
}

#[test]
fn a_try_that_ended_while_the_plugin_was_not_loaded_is_read_back_at_the_load() {
    paced(
        "t.case('read back', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.restart()
           said()
           t.facts(otter, {})
           local called = said()
           t.eq(called[#called], { 'called', { submission = 1, outcome = 'gave_up',
             reason = 'restarted', attempt = 1, retry_at_ms = t.now_ms() + 5000 } })
           t.eq(t.calls(), 1)
         end)",
    );
}

#[test]
fn a_plugin_turned_off_for_a_pane_takes_back_what_it_has_in_flight_there() {
    paced(
        "t.case('turned off', function()
           local otter = t.pane{ callsign = 'otter' }
           local heron = t.pane{ callsign = 'heron' }
           t.facts(otter, { model = 'c' })
           t.facts(heron, { model = 'h' })
           t.pane_config(otter, { enabled = false })
           t.eq(t.cancels(), { 'c' })
         end)",
    );
}

/// The ending is in the plugin's store file, which is what a daemon's successor is handed.
#[test]
fn an_ending_held_for_a_pane_turned_off_is_told_once_after_a_handoff_and_turning_it_on() {
    paced(
        "t.case('held through a handoff', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.pane_config(otter, { enabled = false })
           t.finish('c', 'cancelled')
           t.handoff()
           t.eq(said(), { { 'called', { submission = 1, attempt = 0 } } })
           t.pane_config(otter, { enabled = true })
           t.eq(said(), {
             { 'ended', { submission = 1, outcome = 'cancelled', attempt = 1,
                          retry_at_ms = t.now_ms() } },
           })
           t.handoff()
           t.pane_config(otter, { enabled = false })
           t.pane_config(otter, { enabled = true })
           t.eq(said(), {})
         end)",
    );
}

const NAMED: &str = "muster.on('pane.facts', function(ev) \
     local pane = muster.pane(ev.pane) \
     pane:compact{ operation = pane.facts.model } end)";

#[test]
fn past_64_for_a_pane_the_oldest_ending_goes_and_status_counts_it() {
    let mut bench = Bench::running(NAMED);
    let otter = bench.pane("otter");
    for at in 1..=65_u64 {
        bench.facts(&otter, json!({ "model": format!("o{at}") }));
        bench.finish(at, muster_verbs::Ending::done());
    }
    let status = bench.status("subject");
    assert_eq!((status.operations, status.operations_forgotten), (64, 1));
    // The daemon is asked again about the one that went, and not about the newest.
    assert_eq!(bench.host.recorded().calls, 65);
    bench.facts(&otter, json!({ "model": "o65" }));
    assert_eq!(bench.host.recorded().calls, 65);
    bench.facts(&otter, json!({ "model": "o1" }));
    assert_eq!(bench.host.recorded().calls, 66);
}

#[test]
fn past_2048_for_a_plugin_the_oldest_ending_goes() {
    let mut bench = Bench::running(NAMED);
    let mut submission = 0;
    for pane in 0..33 {
        let pane = bench.pane(&format!("pane{pane}"));
        for at in 0..64 {
            submission += 1;
            bench.facts(&pane, json!({ "model": format!("{}:{at}", pane.id) }));
            bench.finish(submission, muster_verbs::Ending::done());
        }
    }
    let status = bench.status("subject");
    assert_eq!((status.operations, status.operations_forgotten), (2048, 64));
}

/// The ending leaves the store's file before its listener runs. Were it to leave only with the
/// next save, a daemon killed in between would tell it again from the file, and an ending is
/// told at most once (`docs/contracts.md`, section 5.4).
#[test]
fn a_held_ending_is_not_told_again_by_a_daemon_killed_after_its_listener_ran() {
    const HOLDS: &str = "muster.on('pane.facts', function(ev)
        muster.pane(ev.pane):compact{ operation = 'c' }
      end)
      muster.on('intent.ended', function(ev) print('ended ' .. ev.outcome) end)";
    let mut bench = Bench::running(HOLDS);
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));
    bench.enable_for("subject", &otter, false);
    bench.finish(1, muster_verbs::Ending::cancelled());
    bench.runtime.flush();
    assert!(bench.printed().is_empty(), "held while the plugin is off for the pane");

    bench.enable_for("subject", &otter, true);
    assert_eq!(bench.printed(), ["ended cancelled"]);

    bench.crash();
    bench.load(&[crate::bench::plugin("subject", HOLDS)]);
    assert!(bench.printed().is_empty(), "told again: {:?}", bench.printed());
}

#[test]
fn a_held_ending_whose_removal_cannot_be_saved_stays_held_until_it_can() {
    const HOLDS: &str = "muster.on('pane.facts', function(ev)
        muster.pane(ev.pane):compact{ operation = 'c' }
      end)
      muster.on('intent.ended', function(ev) print('ended ' .. ev.outcome) end)";
    let mut bench = Bench::running(HOLDS);
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));
    bench.enable_for("subject", &otter, false);
    bench.finish(1, muster_verbs::Ending::cancelled());
    bench.runtime.flush();

    bench.store.fail_saves(true);
    bench.enable_for("subject", &otter, true);
    assert!(bench.printed().is_empty(), "told with its removal unsaved: {:?}", bench.printed());

    bench.store.fail_saves(false);
    bench.enable_for("subject", &otter, true);
    assert_eq!(bench.printed(), ["ended cancelled"]);
}
