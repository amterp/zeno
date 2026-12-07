//! `ui.pick` and `ui.input`: an action's handler suspended on a question for the person.

use muster_lua::prompt::{Kind, MOST_WAITING, Prompt};
use muster_lua::runtime::{Call, Caller, Outcome, Ran};

use crate::bench::{Bench, plugin};

const ASKS: &str = r"
muster.action('color', { title = 'Color', interactive = true }, function()
  local color = ui.pick{ title = 'Which color?', options = { 'red', 'green' } }
  return 'picked ' .. tostring(color)
end)
muster.action('name', { title = 'Name', interactive = true }, function()
  local name = ui.input{ title = 'Name it', placeholder = 'a name' }
  return 'named ' .. tostring(name) .. ' with ' .. tostring(muster.store:get('seen'))
end)
muster.action('see', { title = 'See' }, function()
  muster.store:set('seen', 'later')
  return 'saw'
end)
muster.action('both', { title = 'Both', interactive = true }, function()
  local first = ui.input{ title = 'First' }
  local second = ui.input{ title = 'Second' }
  return tostring(first) .. '+' .. tostring(second)
end)
";

fn at_window() -> Call {
    Call { interactive: true, ..Call::from(Caller::Omni) }
}

fn asked(ran: Ran) -> Prompt {
    match ran {
        Ran::Asks(prompt) => prompt,
        Ran::Done(outcome) => panic!("the handler finished instead of asking: {outcome:?}"),
    }
}

fn done(ran: Ran) -> Outcome {
    match ran {
        Ran::Done(outcome) => outcome,
        Ran::Asks(prompt) => panic!("the handler asked instead of finishing: {prompt:?}"),
    }
}

fn said(ran: Ran) -> (i32, String) {
    let outcome = done(ran);
    (outcome.exit, if outcome.exit == 0 { outcome.stdout } else { outcome.stderr })
}

#[test]
fn a_pick_gives_the_handler_the_option_picked_and_nil_when_dismissed() {
    let mut bench = Bench::running(ASKS);
    let prompt = asked(bench.runtime.start_action("subject.color", &at_window()));
    assert_eq!(prompt.plugin.as_str(), "subject");
    assert_eq!(prompt.asks.title, "Which color?");
    assert_eq!(
        prompt.asks.kind,
        Kind::Pick { options: vec!["red".to_string(), "green".to_string()] }
    );
    assert_eq!(bench.runtime.prompts(), std::slice::from_ref(&prompt));
    let answered = bench.runtime.answer_prompt(prompt.id, Some("green".to_string()));
    assert_eq!(said(answered), (0, "picked green".to_string()));
    assert!(bench.runtime.prompts().is_empty());

    let prompt = asked(bench.runtime.start_action("subject.color", &at_window()));
    assert_eq!(said(bench.runtime.answer_prompt(prompt.id, None)), (0, "picked nil".to_string()));

    // An answer that was never offered is no answer.
    let prompt = asked(bench.runtime.start_action("subject.color", &at_window()));
    let answered = bench.runtime.answer_prompt(prompt.id, Some("blue".to_string()));
    assert_eq!(said(answered), (0, "picked nil".to_string()));
}

#[test]
fn another_handler_runs_while_one_waits_and_the_resumed_one_reads_the_present() {
    let mut bench = Bench::running(ASKS);
    let prompt = asked(bench.runtime.start_action("subject.name", &at_window()));
    assert_eq!(prompt.asks.kind, Kind::Input { placeholder: "a name".to_string() });

    let saw = bench.runtime.run_action("subject.see", &Call::from(Caller::Cli));
    assert_eq!((saw.exit, saw.stdout.as_str()), (0, "saw"));

    let answered = bench.runtime.answer_prompt(prompt.id, Some("otter".to_string()));
    assert_eq!(said(answered), (0, "named otter with later".to_string()));
}

#[test]
fn a_handler_can_ask_twice_and_each_answer_reaches_its_own_question() {
    let mut bench = Bench::running(ASKS);
    let first = asked(bench.runtime.start_action("subject.both", &at_window()));
    assert_eq!(first.asks.title, "First");
    let second = asked(bench.runtime.answer_prompt(first.id, Some("a".to_string())));
    assert_eq!(second.asks.title, "Second");
    assert_ne!(first.id, second.id);
    let gone = bench.runtime.answer_prompt(first.id, Some("again".to_string()));
    assert_eq!(done(gone).exit, 1);
    let answered = bench.runtime.answer_prompt(second.id, Some("b".to_string()));
    assert_eq!(said(answered), (0, "a+b".to_string()));
}

#[test]
fn a_plugin_has_room_for_eight_waiting_handlers_and_the_ninth_is_refused() {
    let mut bench = Bench::running(ASKS);
    let waiting: Vec<Prompt> = (0..MOST_WAITING)
        .map(|_| asked(bench.runtime.start_action("subject.name", &at_window())))
        .collect();
    let (exit, error) = said(bench.runtime.start_action("subject.name", &at_window()));
    assert_eq!(exit, 1);
    assert!(error.contains("8 of this plugin's handlers are already waiting"), "{error}");
    assert_eq!(bench.runtime.prompts(), waiting);

    // One answered makes room for one more.
    done(bench.runtime.answer_prompt(waiting[0].id, None));
    asked(bench.runtime.start_action("subject.name", &at_window()));
}

#[test]
fn a_reload_ends_a_waiting_handler_and_its_answer_fails() {
    let mut bench = Bench::running(ASKS);
    let prompt = asked(bench.runtime.start_action("subject.color", &at_window()));
    bench.load(&[plugin("subject", &format!("{ASKS}\n-- changed"))]);
    assert!(bench.runtime.prompts().is_empty());
    let (exit, error) = said(bench.runtime.answer_prompt(prompt.id, Some("red".to_string())));
    assert_eq!(exit, 1);
    assert!(error.contains("no longer open"), "{error}");
}

#[test]
fn a_handler_with_nobody_left_to_ask_is_given_nil_and_raises_if_it_asks_again() {
    let mut bench = Bench::running(&format!(
        "{ASKS}
muster.action('insist', {{ title = 'Insist', interactive = true }}, function()
  local name
  repeat name = ui.input{{ title = 'Name it' }} until name
  return name
end)"
    ));
    let prompt = asked(bench.runtime.start_action("subject.color", &at_window()));
    let outcome = bench.runtime.abandon_prompt(prompt.id);
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "picked nil"));

    let prompt = asked(bench.runtime.start_action("subject.insist", &at_window()));
    let outcome = bench.runtime.abandon_prompt(prompt.id);
    assert_eq!(outcome.exit, 1);
    assert!(outcome.stderr.contains("only an action run from a window"), "{outcome:?}");
    assert!(bench.runtime.prompts().is_empty());
}

#[test]
fn a_question_from_before_a_restart_is_never_taken_for_one_asked_since() {
    let mut bench = Bench::running(ASKS);
    let before = asked(bench.runtime.start_action("subject.name", &at_window()));
    bench.advance(std::time::Duration::from_secs(1));
    bench.crash();
    bench.load(&[plugin("subject", ASKS)]);
    let since = asked(bench.runtime.start_action("subject.name", &at_window()));

    assert_eq!(done(bench.runtime.answer_prompt(before.id, Some("stale".to_string()))).exit, 1);
    assert_eq!(bench.runtime.prompts(), [since]);
}

#[test]
fn only_an_action_a_person_ran_from_a_window_can_ask() {
    let mut bench = Bench::running(
        r"
muster.action('ask', { title = 'Ask' }, function() return ui.input{ title = 'Name' } end)
muster.action('nested', { title = 'Nested', interactive = true }, function()
  local co = coroutine.create(function() return ui.input{ title = 'Name' } end)
  local ok, problem = coroutine.resume(co)
  return tostring(ok) .. ' ' .. tostring(problem)
end)
muster.action('wrong', { title = 'Wrong', interactive = true }, function()
  return ui.pick{ title = 'None', options = {} }
end)
",
    );
    let outcome = bench.runtime.run_action("subject.ask", &Call::from(Caller::Cli));
    assert_eq!(outcome.exit, 1);
    assert!(outcome.stderr.contains("only an action run from a window"), "{outcome:?}");

    let (exit, nested) = said(bench.runtime.start_action("subject.nested", &at_window()));
    assert_eq!(exit, 0);
    assert!(nested.starts_with("false "), "{nested}");
    assert!(nested.contains("not from a coroutine"), "{nested}");

    let (exit, wrong) = said(bench.runtime.start_action("subject.wrong", &at_window()));
    assert_eq!(exit, 1);
    assert!(wrong.contains("`options` must hold 1 to 256 strings"), "{wrong}");
    assert!(bench.runtime.prompts().is_empty());
}

#[test]
fn a_resumed_handler_runs_under_a_budget_of_its_own() {
    let mut bench = Bench::running(
        r"
muster.action('spin', { title = 'Spin', interactive = true }, function()
  ui.input{ title = 'Go?' }
  while true do end
end)
",
    );
    let prompt = asked(bench.runtime.start_action("subject.spin", &at_window()));
    let (exit, error) = said(bench.runtime.answer_prompt(prompt.id, Some("go".to_string())));
    assert_eq!(exit, 1);
    assert!(error.contains("ran past its budget"), "{error}");
}

#[test]
fn asking_raises_for_a_caller_that_cannot_show_the_question() {
    let mut bench = Bench::running(ASKS);
    let outcome = bench.runtime.run_action("subject.both", &at_window());
    assert_eq!(outcome.exit, 1);
    assert!(outcome.stderr.contains("only an action run from a window"), "{outcome:?}");
    assert!(bench.runtime.prompts().is_empty());
}
