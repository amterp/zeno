//! `ui.pick`, `ui.input` and `ui.confirm`: an action's handler suspended on a question for the person.

use zeno_core::overlay::Tone;
use zeno_core::plugin_prompt::{Confirm, Pick, PickOption, PluginAsks, PluginReply};
use zeno_lua::prompt::{MOST_WAITING, Prompt};
use zeno_lua::runtime::{Call, Caller, Outcome, Ran};

use crate::bench::{Bench, plugin};

const ASKS: &str = r"
zeno.action('color', { title = 'Color', interactive = true }, function()
  local color = ui.pick{ title = 'Which color?', options = { 'red', 'green' } }
  return 'picked ' .. tostring(color)
end)
zeno.action('name', { title = 'Name', interactive = true }, function()
  local name = ui.input{ title = 'Name it', placeholder = 'a name' }
  return 'named ' .. tostring(name) .. ' with ' .. tostring(zeno.store:get('seen'))
end)
zeno.action('see', { title = 'See' }, function()
  zeno.store:set('seen', 'later')
  return 'saw'
end)
zeno.action('both', { title = 'Both', interactive = true }, function()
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
        other => panic!("the handler did not ask: {other:?}"),
    }
}

fn text(said: &str) -> PluginReply {
    PluginReply::Text(said.to_string())
}

fn yes(typed: &str) -> PluginReply {
    PluginReply::Confirmed { typed: typed.to_string() }
}

fn done(ran: Ran) -> Outcome {
    match ran {
        Ran::Done(outcome) => outcome,
        other => panic!("the handler did not finish: {other:?}"),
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
        PluginAsks::Pick(Pick::one_of(["red".to_string(), "green".to_string()]))
    );
    assert_eq!(bench.runtime.prompts(), std::slice::from_ref(&prompt));
    let answered = bench.runtime.answer_prompt(prompt.id, Some(text("green")));
    assert_eq!(said(answered), (0, "picked green".to_string()));
    assert!(bench.runtime.prompts().is_empty());

    let prompt = asked(bench.runtime.start_action("subject.color", &at_window()));
    assert_eq!(said(bench.runtime.answer_prompt(prompt.id, None)), (0, "picked nil".to_string()));

    // An answer that was never offered is no answer.
    let prompt = asked(bench.runtime.start_action("subject.color", &at_window()));
    let answered = bench.runtime.answer_prompt(prompt.id, Some(text("blue")));
    assert_eq!(said(answered), (0, "picked nil".to_string()));
}

#[test]
fn another_handler_runs_while_one_waits_and_the_resumed_one_reads_the_present() {
    let mut bench = Bench::running(ASKS);
    let prompt = asked(bench.runtime.start_action("subject.name", &at_window()));
    assert_eq!(prompt.asks.kind, PluginAsks::Input { placeholder: "a name".to_string() });

    let saw = bench.runtime.run_action("subject.see", &Call::from(Caller::Cli));
    assert_eq!((saw.exit, saw.stdout.as_str()), (0, "saw"));

    let answered = bench.runtime.answer_prompt(prompt.id, Some(text("otter")));
    assert_eq!(said(answered), (0, "named otter with later".to_string()));
}

#[test]
fn a_handler_can_ask_twice_and_each_answer_reaches_its_own_question() {
    let mut bench = Bench::running(ASKS);
    let first = asked(bench.runtime.start_action("subject.both", &at_window()));
    assert_eq!(first.asks.title, "First");
    let second = asked(bench.runtime.answer_prompt(first.id, Some(text("a"))));
    assert_eq!(second.asks.title, "Second");
    assert_ne!(first.id, second.id);
    let gone = bench.runtime.answer_prompt(first.id, Some(text("again")));
    assert_eq!(done(gone).exit, 1);
    let answered = bench.runtime.answer_prompt(second.id, Some(text("b")));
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
    let (exit, error) = said(bench.runtime.answer_prompt(prompt.id, Some(text("red"))));
    assert_eq!(exit, 1);
    assert!(error.contains("no longer open"), "{error}");
}

#[test]
fn a_handler_with_nobody_left_to_ask_is_given_nil_and_raises_if_it_asks_again() {
    let mut bench = Bench::running(&format!(
        "{ASKS}
zeno.action('insist', {{ title = 'Insist', interactive = true }}, function()
  local name
  repeat name = ui.input{{ title = 'Name it' }} until name
  return name
end)"
    ));
    let prompt = asked(bench.runtime.start_action("subject.color", &at_window()));
    let outcome = done(bench.runtime.abandon_prompt(prompt.id));
    assert_eq!((outcome.exit, outcome.stdout.as_str()), (0, "picked nil"));

    let prompt = asked(bench.runtime.start_action("subject.insist", &at_window()));
    let outcome = done(bench.runtime.abandon_prompt(prompt.id));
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

    assert_eq!(done(bench.runtime.answer_prompt(before.id, Some(text("stale")))).exit, 1);
    assert_eq!(bench.runtime.prompts(), [since]);
}

#[test]
fn only_an_action_a_person_ran_from_a_window_can_ask() {
    let mut bench = Bench::running(
        r"
zeno.action('ask', { title = 'Ask' }, function() return ui.input{ title = 'Name' } end)
zeno.action('nested', { title = 'Nested', interactive = true }, function()
  local co = coroutine.create(function() return ui.input{ title = 'Name' } end)
  local ok, problem = coroutine.resume(co)
  return tostring(ok) .. ' ' .. tostring(problem)
end)
zeno.action('wrong', { title = 'Wrong', interactive = true }, function()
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
    assert!(wrong.contains("`options` must hold 1 to 256 options"), "{wrong}");
    assert!(bench.runtime.prompts().is_empty());
}

#[test]
fn a_resumed_handler_runs_under_a_budget_of_its_own() {
    let mut bench = Bench::running(
        r"
zeno.action('spin', { title = 'Spin', interactive = true }, function()
  ui.input{ title = 'Go?' }
  while true do end
end)
",
    );
    let prompt = asked(bench.runtime.start_action("subject.spin", &at_window()));
    let (exit, error) = said(bench.runtime.answer_prompt(prompt.id, Some(text("go"))));
    assert_eq!(exit, 1);
    assert!(error.contains("ran past its budget"), "{error}");
    assert!(error.contains("init.lua:4") && error.contains("subject.spin"), "{error}");
}

#[test]
fn asking_raises_for_a_caller_that_cannot_show_the_question() {
    let mut bench = Bench::running(ASKS);
    let outcome = bench.runtime.run_action("subject.both", &at_window());
    assert_eq!(outcome.exit, 1);
    assert!(outcome.stderr.contains("only an action run from a window"), "{outcome:?}");
    assert!(bench.runtime.prompts().is_empty());
}

const RESTARTS: &str = r"
zeno.action('restart', { title = 'Restart', interactive = true }, function()
  local ids = ui.pick{
    title = 'Restart which?',
    multiple = true,
    options = {
      { id = 'checkout-api', label = 'Checkout', detail = 'changed', section = 'Suggested',
        selected = true },
      { id = 'accounts', section = 'All services' },
      'pricing',
    },
  }
  return ids and '[' .. table.concat(ids, ' ') .. ']' or 'dismissed'
end)
zeno.action('one', { title = 'One', interactive = true }, function()
  return tostring(ui.pick{
    title = 'Which?', options = { { id = 'a', label = 'Alpha' }, { id = 'b', selected = true } },
  })
end)
";

fn picked(ids: &[&str]) -> PluginReply {
    PluginReply::Picked(ids.iter().map(ToString::to_string).collect())
}

#[test]
fn a_pick_of_several_gives_the_ids_ticked_in_the_order_they_were_offered() {
    let mut bench = Bench::running(RESTARTS);
    let prompt = asked(bench.runtime.start_action("subject.restart", &at_window()));
    let options = vec![
        PickOption {
            id: "checkout-api".to_string(),
            label: "Checkout".to_string(),
            detail: "changed".to_string(),
            section: "Suggested".to_string(),
            selected: true,
        },
        PickOption { section: "All services".to_string(), ..PickOption::plain("accounts") },
        PickOption::plain("pricing"),
    ];
    assert_eq!(prompt.asks.kind, PluginAsks::Pick(Pick { options, multiple: true }));
    bench.runtime.answer_prompt(prompt.id, None);

    for (reply, given) in [
        (Some(picked(&["pricing", "checkout-api"])), "[checkout-api pricing]"),
        (Some(picked(&[])), "[]"),
        (None, "dismissed"),
        // Answers it never offered.
        (Some(picked(&["pricing", "payroll"])), "dismissed"),
        (Some(text("pricing")), "dismissed"),
    ] {
        let prompt = asked(bench.runtime.start_action("subject.restart", &at_window()));
        let ran = bench.runtime.answer_prompt(prompt.id, reply.clone());
        assert_eq!(said(ran), (0, given.to_string()), "{reply:?}");
    }
}

#[test]
fn a_pick_of_one_gives_the_id_and_not_the_label() {
    let mut bench = Bench::running(RESTARTS);
    for (reply, given) in [
        (Some(text("a")), "a"),
        (Some(text("Alpha")), "nil"),
        (Some(picked(&["a"])), "nil"),
        (None, "nil"),
    ] {
        let prompt = asked(bench.runtime.start_action("subject.one", &at_window()));
        let ran = bench.runtime.answer_prompt(prompt.id, reply.clone());
        assert_eq!(said(ran), (0, given.to_string()), "{reply:?}");
    }
}

#[test]
fn a_pick_says_what_is_wrong_with_its_options() {
    for (opts, problem) in [
        ("{ options = 'red' }", "`options` must be a list of strings or tables"),
        ("{ options = { 1 } }", "an option must be a string, or a table with an `id`"),
        ("{ options = { { label = 'Red' } } }", "an option needs an `id`"),
        ("{ options = { { id = '' } } }", "`id` must be a string of 1 to 512 bytes"),
        ("{ options = { { id = 'a', detail = 3 } } }", "`detail` must be a string"),
        ("{ options = { { id = 'a', hint = 'x' } } }", "`hint` is not a field an option takes"),
        ("{ options = { { id = 'a', selected = 1 } } }", "`selected` must be true or false"),
        ("{ options = { 'a', { id = 'a', label = 'A' } } }", "the option `a` is listed twice"),
        ("{ multiple = 'yes', options = { 'a' } }", "`multiple` must be true or false"),
        (
            "{ options = { { id = 'a', selected = true }, { id = 'b', selected = true } } }",
            "only one option may be `selected` without `multiple = true`",
        ),
    ] {
        let mut bench = Bench::running(&format!(
            "zeno.action('ask', {{ title = 'Ask', interactive = true }}, function()
               return ui.pick({opts})
             end)"
        ));
        let (exit, error) = said(bench.runtime.start_action("subject.ask", &at_window()));
        assert_eq!(exit, 1, "{opts}");
        assert!(error.contains(problem), "{opts}: {error}");
    }
}

const CONFIRMS: &str = r"
zeno.action('restart', { title = 'Restart', interactive = true }, function()
  return tostring(ui.confirm{ title = 'Restart 3 services?' })
end)
zeno.action('drop', { title = 'Drop', interactive = true }, function()
  return tostring(ui.confirm{
    title = 'Drop it?',
    body = { markdown = 'Customers are **using** it.' },
    confirm = 'Drop',
    tone = 'error',
    type_to_confirm = 'production',
  })
end)
";

#[test]
fn a_confirm_gives_the_handler_true_and_nil_when_dismissed() {
    let mut bench = Bench::running(CONFIRMS);
    let prompt = asked(bench.runtime.start_action("subject.restart", &at_window()));
    assert_eq!(prompt.asks.title, "Restart 3 services?");
    let plain = Confirm {
        markdown: None,
        label: "Confirm".to_string(),
        tone: Tone::Neutral,
        type_to_confirm: None,
    };
    assert_eq!(prompt.asks.kind, PluginAsks::Confirm(plain));
    assert_eq!(
        said(bench.runtime.answer_prompt(prompt.id, Some(yes("")))),
        (0, "true".to_string())
    );

    // Dismissed, and answered as another kind of question would be.
    for reply in [None, Some(text("yes"))] {
        let prompt = asked(bench.runtime.start_action("subject.restart", &at_window()));
        assert_eq!(said(bench.runtime.answer_prompt(prompt.id, reply)), (0, "nil".to_string()));
    }
}

#[test]
fn a_confirm_that_asks_for_a_word_is_no_yes_without_exactly_that_word() {
    let mut bench = Bench::running(CONFIRMS);
    for (typed, given) in [
        ("production", "true"),
        ("Production", "nil"),
        ("production ", "nil"),
        ("produc", "nil"),
        ("", "nil"),
    ] {
        let prompt = asked(bench.runtime.start_action("subject.drop", &at_window()));
        assert_eq!(
            prompt.asks.kind,
            PluginAsks::Confirm(Confirm {
                markdown: Some("Customers are **using** it.".to_string()),
                label: "Drop".to_string(),
                tone: Tone::Error,
                type_to_confirm: Some("production".to_string()),
            })
        );
        let ran = bench.runtime.answer_prompt(prompt.id, Some(yes(typed)));
        assert_eq!(said(ran), (0, given.to_string()), "{typed:?}");
    }
}

#[test]
fn return_alone_confirms_no_error_unless_a_word_was_typed() {
    let confirm = |tone, asks_for: Option<&str>| Confirm {
        markdown: None,
        label: "Go".to_string(),
        tone,
        type_to_confirm: asks_for.map(str::to_string),
    };
    for tone in Tone::ALL {
        assert_eq!(confirm(tone, None).return_confirms(), tone != Tone::Error, "{tone:?}");
        assert!(confirm(tone, Some("production")).return_confirms(), "{tone:?}");
    }
}

#[test]
fn a_confirm_says_which_of_its_fields_is_wrong() {
    for (opts, problem) in [
        ("{}", "`title` is required"),
        ("{ title = 'Go?', label = 'Go' }", "`label` is not a field it takes"),
        ("{ title = 'Go?', confirm = '' }", "`confirm` must be 1 to 40 characters"),
        ("{ title = 'Go?', confirm = ('x'):rep(41) }", "`confirm` must be 1 to 40 characters"),
        ("{ title = 'Go?', tone = 'critical' }", "`critical` is not a tone; the tones are neutral"),
        ("{ title = 'Go?', body = 'text' }", "`body` must be a table holding `markdown`"),
        ("{ title = 'Go?', body = { html = 'x' } }", "`body.html` is not a field it takes"),
        ("{ title = 'Go?', body = { markdown = ('x'):rep(16385) } }", "longer than 16384 bytes"),
        ("{ title = 'Go?', type_to_confirm = '' }", "`type_to_confirm` must be one line"),
        ("{ title = 'Go?', type_to_confirm = 'a\\nb' }", "`type_to_confirm` must be one line"),
        ("{ title = 'Go?', type_to_confirm = 'a ' }", "`type_to_confirm` must be one line"),
    ] {
        let mut bench = Bench::running(&format!(
            "zeno.action('ask', {{ title = 'Ask', interactive = true }}, function()
               return ui.confirm({opts})
             end)"
        ));
        let (exit, error) = said(bench.runtime.start_action("subject.ask", &at_window()));
        assert_eq!(exit, 1, "{opts}");
        assert!(error.contains(problem), "{opts}: {error}");
    }
}
