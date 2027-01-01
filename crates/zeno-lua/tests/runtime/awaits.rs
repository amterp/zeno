//! `await = true` on a verb: an action's or a command's handler suspended until the try ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use zeno_core::composition::WindowName;
use zeno_core::plugin_action::ActionWindow;
use zeno_lua::host::{Clock, FakeClock, Kind, PluginId};
use zeno_lua::loader::PluginSource;
use zeno_lua::prompt::MOST_WAITING;
use zeno_lua::runtime::{Call, Caller, Outcome, Ran};
use zeno_lua::{Limits, Runtime};
use zeno_verbs::{Detail, Ending, Reason};

use crate::bench::{Bench, plugin};

const WAITS: &str = r"
local function told(ended)
  return ended.outcome .. ' ' .. tostring(ended.reason) .. ' ' .. tostring(ended.submission)
end
zeno.on('intent.ended', function(ev) print('heard ' .. ev.operation) end)
zeno.action('shut', { title = 'Shut', pane = 'required' }, function(ctx)
  local ended = ctx.pane:close{ operation = 'shut', await = true }
  print('resumed')
  return told(ended)
end)
zeno.action('twice', { title = 'Twice', pane = 'required' }, function(ctx)
  local first = ctx.pane:type_line('one', { await = true })
  local second = ctx.pane:type_line('two', { await = true })
  return first.outcome .. '+' .. second.outcome
end)
zeno.action('ask', { title = 'Ask', pane = 'required', interactive = true }, function(ctx)
  ctx.pane:type_line('one', { await = true })
  return 'said ' .. tostring(ui.input{ title = 'And?' })
end)
zeno.action('apart', { title = 'Apart', pane = 'required' }, function(ctx)
  local co = coroutine.create(function() ctx.pane:type_line('one', { await = true }) end)
  local _, problem = coroutine.resume(co)
  return tostring(problem)
end)
zeno.action('spin', { title = 'Spin', pane = 'required' }, function(ctx)
  while true do ctx.pane:type_line('again', { await = true }) end
end)
zeno.command('shut', { summary = 'Shut a pane', run = function(ctx)
  return told(ctx.pane:close{ await = true })
end })
zeno.on('pane.facts', function(ev)
  zeno.pane(ev.pane):type_line('late', { await = true })
end)
";

fn on(pane: &str) -> Call {
    Call { pane: Some(pane.to_string()), ..Call::from(Caller::Cli) }
}

fn run_of(ran: &Ran) -> u64 {
    match ran {
        Ran::Waits(run) => *run,
        other => panic!("the handler did not wait: {other:?}"),
    }
}

fn done(ran: Ran) -> Outcome {
    match ran {
        Ran::Done(outcome) => outcome,
        other => panic!("the handler did not finish: {other:?}"),
    }
}

fn said(outcome: &Outcome) -> (i32, &str) {
    (outcome.exit, if outcome.exit == 0 { &outcome.stdout } else { &outcome.stderr })
}

#[test]
fn an_action_that_awaits_is_resumed_with_the_intent_as_it_ended() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    let run = run_of(&bench.runtime.start_action("subject.shut", &on("id-otter")));
    assert!(bench.runtime.take_finished().is_empty(), "nothing has ended");

    bench.finish(1, Ending::refused(Reason::Busy));
    let mut finished = bench.runtime.take_finished();
    assert_eq!(finished.len(), 1);
    let (finished_run, ran) = finished.remove(0);
    assert_eq!(finished_run, run);
    assert_eq!(said(&done(ran)), (0, "refused busy 1"));
    // A listener hears the ending as it always did, before the handler that waited goes on.
    assert_eq!(bench.printed(), ["heard shut", "resumed"]);
    assert!(bench.runtime.take_finished().is_empty(), "a run is told of once");
}

#[test]
fn scratchpad_docs_example_reports_a_refused_focus() {
    let doc = include_str!("../../../../docs/cli/plugins.md");
    let (_, section) = doc.split_once("## Example: a toggleable scratchpad").unwrap();
    let (_, after_fence) = section.split_once("```lua\n").unwrap();
    let (lua, _) = after_fence.split_once("\n```").unwrap();
    let mut bench = Bench::new();
    let reports = bench.load(&[PluginSource::user(&[("init.lua", lua)]).unwrap()]);
    assert!(bench.loaded("user"), "{reports:?}");
    let scratchpad = bench.pane("scratchpad");
    let call = Call {
        window: Some(ActionWindow { id: WindowName::new("window-1"), tab: None, pane: None }),
        ..Call::from(Caller::Cli)
    };

    let run = run_of(&bench.runtime.start_action("user.scratchpad", &call));
    bench.finish(
        1,
        Ending {
            detail: Some(Detail::Made { pane: scratchpad.id, callsign: scratchpad.callsign }),
            ..Ending::done()
        },
    );
    assert!(bench.runtime.take_finished().is_empty(), "the action is waiting for focus");
    bench.finish(2, Ending::refused(Reason::Busy));

    let (finished_run, outcome) = bench.runtime.take_finished().pop().expect("action finished");
    assert_eq!(finished_run, run);
    let outcome = done(outcome);
    assert_eq!(said(&outcome), (1, "busy"));
    assert!(outcome.stdout.is_empty());
}

/// Two runs of an action call one operation while its try is in flight, as a key pressed twice
/// does, and the one ending resumes both.
#[test]
fn every_handler_waiting_on_one_ending_is_resumed() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    let first = run_of(&bench.runtime.start_action("subject.shut", &on("id-otter")));
    let second = run_of(&bench.runtime.start_action("subject.shut", &on("id-otter")));
    assert_eq!(bench.host.recorded().submissions.len(), 1, "one try serves both");

    bench.finish(1, Ending::done());
    let finished = bench.runtime.take_finished();
    let runs: Vec<u64> = finished.iter().map(|(run, _)| *run).collect();
    assert_eq!(runs, [first, second]);
    for (_, ran) in finished {
        assert_eq!(said(&done(ran)), (0, "done nil 1"));
    }
}

#[test]
fn a_handler_may_await_one_verb_after_another() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    let run = run_of(&bench.runtime.start_action("subject.twice", &on("id-otter")));
    bench.finish(1, Ending::done());
    assert!(bench.runtime.take_finished().is_empty(), "it waits on the second");
    bench.finish(2, Ending::gave_up(Reason::Unreachable));
    let finished = bench.runtime.take_finished();
    assert_eq!(
        finished,
        [(run, Ran::Done(Outcome { stdout: "done+gave_up".into(), ..Outcome::default() }))]
    );
}

#[test]
fn a_command_that_awaits_is_resumed_too() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    let run = run_of(&bench.runtime.start_command(&["shut".to_string()], &on("id-otter")));
    bench.finish(1, Ending::done());
    let mut finished = bench.runtime.take_finished();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].0, run);
    assert_eq!(said(&done(finished.remove(0).1)), (0, "done nil 1"));
}

#[test]
fn a_call_that_ends_at_the_call_returns_without_waiting() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    bench.host.recorded().refuse_with = Some(Reason::RateLimited);
    let outcome = done(bench.runtime.start_action("subject.shut", &on("id-otter")));
    assert_eq!(said(&outcome), (0, "refused rate_limited nil"));
}

#[test]
fn await_raises_where_no_handler_can_be_suspended() {
    let mut bench = Bench::running(WAITS);
    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    let errors = bench.logged("plugin.handler.error");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0]["error"].contains("listen for `intent.ended`"), "{errors:?}");
    assert!(bench.host.recorded().submissions.is_empty(), "nothing was asked for");

    let outcome = done(bench.runtime.start_action("subject.apart", &on("id-otter")));
    assert!(outcome.stdout.contains("not in a coroutine"), "{outcome:?}");
    assert!(bench.host.recorded().submissions.is_empty(), "nothing was asked for");
}

#[test]
fn a_caller_that_cannot_wait_is_answered_and_the_handler_is_dropped() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    let outcome = bench.runtime.run_action("subject.shut", &on("id-otter"));
    assert_eq!(outcome.exit, 1);
    assert!(outcome.stderr.contains("cannot wait"), "{outcome:?}");
    // The intent is untouched, and ends for whoever listens.
    bench.finish(1, Ending::done());
    assert!(bench.runtime.take_finished().is_empty());
    assert_eq!(bench.printed(), ["heard shut"]);
}

#[test]
fn only_so_many_handlers_wait_at_once() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    for _ in 0..MOST_WAITING {
        run_of(&bench.runtime.start_action("subject.twice", &on("id-otter")));
    }
    let outcome = done(bench.runtime.start_action("subject.twice", &on("id-otter")));
    assert_eq!(outcome.exit, 1);
    assert!(outcome.stderr.contains("already waiting"), "{outcome:?}");
    let submissions = bench.host.recorded().submissions.len();
    assert_eq!(submissions, MOST_WAITING, "the ninth asked for nothing");
}

#[test]
fn a_handler_that_waited_may_ask_the_person_at_its_window() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    let at_window = Call { interactive: true, caller: Caller::Omni, ..on("id-otter") };
    let run = run_of(&bench.runtime.start_action("subject.ask", &at_window));
    bench.finish(1, Ending::done());
    let mut finished = bench.runtime.take_finished();
    assert_eq!(finished.len(), 1);
    let (finished_run, ran) = finished.remove(0);
    assert_eq!(finished_run, run);
    let Ran::Asks(prompt) = ran else { panic!("the handler did not ask: {ran:?}") };
    let answered = done(bench.runtime.answer_prompt(
        prompt.id,
        Some(zeno_core::plugin_prompt::PluginReply::Text("yes".to_string())),
    ));
    assert_eq!(said(&answered), (0, "said yes"));
}

#[test]
fn a_reload_fails_the_handlers_that_waited() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    let run = run_of(&bench.runtime.start_action("subject.shut", &on("id-otter")));
    bench.load(&[plugin("subject", &format!("{WAITS}\n-- edited"))]);
    let mut finished = bench.runtime.take_finished();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].0, run);
    let outcome = done(finished.remove(0).1);
    assert_eq!(outcome.exit, 1);
    assert!(outcome.stderr.contains("reloaded or stopped"), "{outcome:?}");
    // The intent outlives the handler: its ending is heard by the plugin as it is now.
    bench.finish(1, Ending::done());
    assert!(bench.runtime.take_finished().is_empty());
    assert_eq!(bench.printed(), ["heard shut"]);
}

#[test]
fn turning_the_plugin_off_fails_the_handlers_that_waited() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    let run = run_of(&bench.runtime.start_action("subject.shut", &on("id-otter")));
    bench.runtime.disable(&PluginId::new("subject").unwrap());
    let finished = bench.runtime.take_finished();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].0, run);
}

#[test]
fn a_handoff_answers_the_handlers_that_waited_to_try_again() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    let run = run_of(&bench.runtime.start_action("subject.shut", &on("id-otter")));
    bench.runtime.quiesce();
    let mut finished = bench.runtime.take_finished();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].0, run);
    assert_eq!(done(finished.remove(0).1).exit, 75);
}

/// A clock whose every reading of the thread's CPU time is 100 ms past the last.
struct Ticking {
    wall: Arc<FakeClock>,
    reads: AtomicU64,
}

impl Clock for Ticking {
    fn now_ms(&self) -> u64 {
        self.wall.now_ms()
    }
    fn monotonic(&self) -> Duration {
        self.wall.monotonic()
    }
    fn thread_cpu(&self) -> Duration {
        Duration::from_millis(100 * self.reads.fetch_add(1, Ordering::Relaxed))
    }
}

#[test]
fn the_steps_of_one_call_share_a_cpu_budget() {
    let mut bench = Bench::new();
    let limits = Limits { call_cpu: Duration::from_secs(1), ..Limits::default() };
    let ticking = Arc::new(Ticking { wall: Arc::clone(&bench.clock), reads: AtomicU64::new(0) });
    bench.runtime =
        Runtime::new(Box::new(bench.host.clone()), ticking, Box::new(bench.store.clone()), limits);
    bench.load(&[plugin("subject", WAITS)]);
    bench.pane("otter");
    let run = run_of(&bench.runtime.start_action("subject.spin", &on("id-otter")));
    let mut ended = Vec::new();
    for submission in 1..=20 {
        bench.finish(submission, Ending::done());
        ended = bench.runtime.take_finished();
        if !ended.is_empty() {
            break;
        }
    }
    assert_eq!(ended.len(), 1, "a handler that waits for ever is stopped");
    assert_eq!(ended[0].0, run);
    let outcome = done(ended.remove(0).1);
    assert_eq!(outcome.exit, 1);
    assert!(outcome.stderr.contains("more than 1000 ms of CPU"), "{outcome:?}");
}

#[test]
fn an_ending_for_another_plugin_resumes_nothing() {
    let mut bench = Bench::running(WAITS);
    bench.pane("otter");
    run_of(&bench.runtime.start_action("subject.shut", &on("id-otter")));
    bench.tell(Kind::Resync);
    assert!(bench.runtime.take_finished().is_empty());
}
