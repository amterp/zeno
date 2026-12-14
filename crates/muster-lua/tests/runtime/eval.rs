//! A chunk run once: what it prints and returns comes back, it may wait as an action may, and
//! nothing of it is left when it ends.

use std::time::Duration;

use muster_lua::host::ExecResult;
use muster_lua::runtime::{Call, Caller, Eval, Outcome, Ran};
use muster_verbs::Ending;

use crate::bench::{Bench, healthy};

fn eval(source: &str) -> Eval {
    Eval {
        source: source.to_string(),
        chunk_name: "script.lua".to_string(),
        call: Call::from(Caller::Cli),
    }
}

fn done(ran: Ran) -> Outcome {
    match ran {
        Ran::Done(outcome) => outcome,
        other => panic!("the script did not finish: {other:?}"),
    }
}

fn run_of(ran: &Ran) -> u64 {
    match ran {
        Ran::Waits(run) => *run,
        other => panic!("the script did not wait: {other:?}"),
    }
}

fn plugins(bench: &Bench) -> Vec<String> {
    bench.runtime.status().into_iter().map(|status| status.plugin.to_string()).collect()
}

#[test]
fn what_a_script_prints_and_returns_comes_back_and_no_plugin_is_left() {
    let mut bench = Bench::new();
    bench.load(&[healthy()]);
    bench.pane("otter");
    let outcome = done(bench.runtime.start_eval(&eval(
        "print('one', 2) print('two') \
         local names = {} \
         for _, pane in ipairs(muster.panes()) do names[#names + 1] = pane.callsign end \
         return { panes = names, count = #names }",
    )));
    assert_eq!(outcome.exit, 0, "{outcome:?}");
    assert_eq!(outcome.stdout, "one\t2\ntwo\n");
    assert_eq!(outcome.json, Some(serde_json::json!({ "panes": ["otter"], "count": 1 })));
    assert!(bench.printed().is_empty(), "a script's prints are its caller's, not the log's");
    assert_eq!(plugins(&bench), ["healthy"]);
    assert!(bench.runtime.export().iter().all(|(who, _)| who.name.as_str() == "healthy"));

    assert_eq!(done(bench.runtime.start_eval(&eval("return 'text'"))).json, Some("text".into()));
    assert_eq!(done(bench.runtime.start_eval(&eval("print('only')"))).json, None);
    assert_eq!(bench.load(&[healthy()]).len(), 1);
}

#[test]
fn a_script_that_fails_says_where_and_keeps_what_it_printed() {
    let mut bench = Bench::new();
    let raised = done(bench.runtime.start_eval(&eval("print('before')\nerror('no')")));
    assert_eq!(raised.exit, 1);
    assert!(raised.stderr.contains("script.lua:2: no"), "{raised:?}");
    assert_eq!(raised.stdout, "before\n");

    let unparsed = done(bench.runtime.start_eval(&eval("return (")));
    assert!(unparsed.stderr.contains("script.lua:1:"), "{unparsed:?}");

    let registers = done(bench.runtime.start_eval(&eval("muster.on('pane.opened', print)")));
    assert_eq!(registers.exit, 1, "a script registers nothing: {registers:?}");

    let unsayable = done(bench.runtime.start_eval(&eval("return print")));
    assert!(unsayable.stderr.contains("JSON cannot say"), "{unsayable:?}");
    assert!(plugins(&bench).is_empty());
}

#[test]
fn workspace_reads_are_empty_without_a_workstation() {
    let mut bench = Bench::new();
    bench.pane("otter");
    let outcome = done(bench.runtime.start_eval(&eval(
        "assert(#muster.windows() == 0 and #muster.displays() == 0)\n\
         assert(#muster.tabs() == 0 and #muster.tabs('unknown') == 0)\n\
         assert(muster.window.focused() == nil and muster.pane.focused() == nil)\n\
         assert(muster.tab.active() == nil and muster.tab.active('unknown') == nil)",
    )));
    assert_eq!(outcome.exit, 0, "{outcome:?}");
}

#[test]
fn a_script_waits_on_a_verb_it_awaits_and_goes_on_from_its_ending() {
    let mut bench = Bench::new();
    bench.pane("otter");
    let ran = bench.runtime.start_eval(&eval(
        "local ended = muster.pane('otter'):close{ await = true } \
         print('resumed') \
         return ended.outcome",
    ));
    let run = run_of(&ran);
    assert!(plugins(&bench).is_empty(), "a waiting script is in no list");
    assert!(bench.runtime.take_finished().is_empty());
    bench.finish(1, Ending::done());
    let finished = bench.runtime.take_finished();
    let [(finished_run, ran)] = finished.as_slice() else { panic!("{finished:?}") };
    assert_eq!(*finished_run, run);
    let outcome = done(ran.clone());
    assert_eq!((outcome.stdout.as_str(), outcome.json), ("resumed\n", Some("done".into())));
    assert!(bench.runtime.export().is_empty());
}

#[test]
fn a_script_waits_on_exec_and_a_cancel_ends_it_and_its_process() {
    let mut bench = Bench::new();
    let delay = Duration::from_millis(20);
    bench.host.expect_exec(delay, ExecResult { stdout: b"hi\n".to_vec(), ..ExecResult::default() });
    let source = "print('started') local result = muster.exec({'echo', 'hi'}) return result.stdout";
    let run = run_of(&bench.runtime.start_eval(&eval(source)));
    bench.clock.advance(delay);
    let (id, result) = bench.host.take_exec().unwrap();
    bench.runtime.exec_finished(id, &result);
    let finished = bench.runtime.take_finished();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].0, run);
    assert_eq!(done(finished[0].1.clone()).json, Some("hi\n".into()));

    bench.host.expect_exec(delay, ExecResult::default());
    let run = run_of(&bench.runtime.start_eval(&eval(source)));
    assert!(bench.host.next_exec().is_some());
    let cancelled =
        bench.runtime.cancel_run(run, "The script was given 1 s and took longer.").unwrap();
    assert_eq!(cancelled.exit, 1);
    assert_eq!(cancelled.stderr, "The script was given 1 s and took longer.");
    assert_eq!(cancelled.stdout, "started\n");
    assert!(bench.host.next_exec().is_none(), "the process it waited on is ended with it");
    assert!(bench.runtime.take_finished().is_empty());
    assert!(bench.runtime.cancel_run(run, "again").is_none());
    assert!(bench.runtime.export().is_empty());
}

#[test]
fn a_handoff_ends_a_waiting_script_as_it_ends_a_waiting_action() {
    let mut bench = Bench::new();
    bench.pane("otter");
    let source = "return muster.pane('otter'):close{ await = true }.outcome";
    let run = run_of(&bench.runtime.start_eval(&eval(source)));
    bench.runtime.quiesce();
    let finished = bench.runtime.take_finished();
    assert_eq!(finished.len(), 1);
    assert_eq!((finished[0].0, done(finished[0].1.clone()).exit), (run, 75));
    assert!(bench.runtime.export().is_empty());
    assert_eq!(done(bench.runtime.start_eval(&eval("return 1"))).exit, 75);
}
