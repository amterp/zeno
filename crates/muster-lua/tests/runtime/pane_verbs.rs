//! The verbs under `muster.pane`: each reaches the host as its intent, under the operation and
//! the guards every verb takes.

use muster_lua::host::{Guards, Intent};
use muster_lua::runtime::{Call, Caller};
use muster_verbs::{Detail, Ending, Expect, Reason, Unless, Want};

use crate::bench::Bench;

fn asked(bench: &Bench) -> Vec<Intent> {
    bench.host.recorded().submissions.iter().map(|submission| submission.intent.clone()).collect()
}

fn errors(bench: &Bench) -> Vec<String> {
    bench.logged("plugin.handler.error").into_iter().map(|record| record["error"].clone()).collect()
}

#[test]
fn each_function_reaches_the_host_as_its_intent() {
    let mut bench = Bench::running(
        "muster.on('pane.opened', function(ev) \
           local pane = muster.pane(ev.pane) \
           muster.pane.rename(pane, 'reviewer') \
           muster.pane.rename(ev.pane, nil, { operation = 'unname' }) \
           muster.pane.color('otter', '#a42e80', { expect = { session = 's1' } }) \
           muster.pane.color(pane) \
           muster.pane.quiet(pane, true, { unless = { 'holding' } }) \
           muster.pane.quiet(pane, false) \
           muster.pane.mark_unread(pane) \
           muster.pane.mark_seen(pane) \
           muster.pane.hide(pane) \
           muster.pane.show(pane) \
         end)",
    );
    bench.pane("otter");
    let pane = || "id-otter".to_string();
    let any = Guards::default;
    assert_eq!(errors(&bench), Vec::<String>::new());
    assert_eq!(
        asked(&bench),
        [
            Intent::Rename { pane: pane(), name: Some("reviewer".into()), guards: any() },
            Intent::Rename { pane: pane(), name: None, guards: any() },
            Intent::Color {
                pane: pane(),
                color: Some("#a42e80".into()),
                guards: Guards {
                    expect: Expect { session: Some(Want::Is("s1".into())), ..Expect::default() },
                    ..any()
                },
            },
            Intent::Color { pane: pane(), color: None, guards: any() },
            Intent::Quiet {
                pane: pane(),
                quiet: true,
                guards: Guards { unless: vec![Unless::Holding], ..any() },
            },
            Intent::Quiet { pane: pane(), quiet: false, guards: any() },
            Intent::Seen { pane: pane(), seen: false, guards: any() },
            Intent::Seen { pane: pane(), seen: true, guards: any() },
            Intent::Hidden { pane: pane(), hidden: true, guards: any() },
            Intent::Hidden { pane: pane(), hidden: false, guards: any() },
        ]
    );
}

const NAMES: &str = "
muster.on('intent.ended', function(ev)
  print('ended', ev.intent, ev.operation, ev.outcome, ev.reason)
end)
muster.on('pane.facts', function(ev)
  local name = muster.pane.rename(ev.pane, 'reviewer', { operation = ev.operation or 'name' })
  print(name.submission, name.intent, name.pane, name.outcome, name.reason, name.already)
end)
";

#[test]
fn a_repeat_under_one_operation_submits_once_and_another_pane_cannot_take_the_name() {
    let mut bench = Bench::running(NAMES);
    let (otter, heron) = (bench.pane("otter"), bench.pane("heron"));
    bench.facts(&otter, serde_json::json!({}));
    bench.facts(&otter, serde_json::json!({}));
    bench.facts(&heron, serde_json::json!({}));
    assert_eq!(asked(&bench).len(), 1, "{:?}", errors(&bench));
    bench.finish(1, Ending::done());
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(asked(&bench).len(), 1, "a done is remembered");
    assert_eq!(
        bench.printed(),
        [
            "1\trename\tid-otter\tnil\tnil\tnil",
            "1\trename\tid-otter\tnil\tnil\tnil",
            "nil\trename\tid-heron\trefused\toperation_reused\tnil",
            "ended\trename\tname\tdone\tnil",
            "1\trename\tid-otter\tdone\tnil\ttrue",
        ]
    );
}

#[test]
fn a_call_past_the_rate_cap_returns_an_intent_that_ended_refused() {
    let mut bench = Bench::running(NAMES);
    let otter = bench.pane("otter");
    bench.host.recorded().refuse_with = Some(Reason::RateLimited);
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(bench.printed(), ["nil\trename\tid-otter\trefused\trate_limited\tnil"]);
}

#[test]
fn a_wrong_argument_or_guard_raises_and_submits_nothing() {
    let mut bench = Bench::running(
        "local function raised(f, ...) local ok, problem = pcall(f, ...) return tostring(problem) end
         muster.action('wrong', { title = 'Wrong' }, function()
           return table.concat({
             raised(muster.pane.quiet, 'otter'),
             raised(muster.pane.rename, 'otter', 7),
             raised(muster.pane.hide, 'otter', { unless = { 'pending' } }),
             raised(muster.pane.show, nil),
             raised(function() muster.pane.later = 1 end),
             tostring(muster.pane('otter').callsign),
           }, '\\n')
         end)",
    );
    bench.pane("otter");
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let said: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(said.len(), 6, "{outcome:?}");
    assert!(said[0].contains("muster.pane.quiet: say true or false after the pane"), "{said:?}");
    assert!(said[1].contains("`name` must be a string"), "{said:?}");
    assert!(said[2].contains("it takes no `pending` guard"), "{said:?}");
    assert!(said[3].contains("muster.pane.show: expected a pane"), "{said:?}");
    assert!(said[4].contains("muster.pane is read-only"), "{said:?}");
    assert_eq!(said[5], "otter");
    assert!(asked(&bench).is_empty());
}

const RESTARTS: &str = "
muster.on('intent.ended', function(ev)
  print('ended', ev.outcome, ev.program, ev.killed, ev.typed)
end)
muster.on('pane.facts', function(ev)
  local restart = muster.pane.restart(ev.pane, { operation = 'again', env = { DEBUG = '1' } })
  print(restart.outcome, restart.program, restart.killed, restart.typed, restart.already)
end)
";

#[test]
fn a_restart_carries_its_variables_and_its_ending_says_what_it_did() {
    let mut bench = Bench::running(RESTARTS);
    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(
        asked(&bench),
        [Intent::Restart {
            pane: "id-otter".into(),
            env: [("DEBUG".to_string(), "1".to_string())].into(),
            guards: Guards::default(),
        }],
        "{:?}",
        errors(&bench)
    );
    bench.finish(
        1,
        Ending::done().with(Detail::Restarted {
            program: "claude".into(),
            killed: false,
            typed: "claude --resume s-1".into(),
        }),
    );
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(
        bench.printed(),
        [
            "nil\tnil\tnil\tnil\tnil",
            "ended\tdone\tclaude\tfalse\tclaude --resume s-1",
            "done\tclaude\tfalse\tclaude --resume s-1\ttrue",
        ]
    );
}

#[test]
fn a_restart_whose_variables_are_not_strings_by_name_raises() {
    let mut bench = Bench::running(
        "muster.on('pane.opened', function(ev) \
           muster.pane.restart(ev.pane, { env = { 'DEBUG=1' } }) \
         end)",
    );
    bench.pane("otter");
    assert!(asked(&bench).is_empty());
    let errors = errors(&bench);
    assert!(errors[0].contains("`env` must be a table of strings by name"), "{errors:?}");
}

const MAKES: &str = "
muster.on('intent.ended', function(ev)
  print('ended', ev.intent, ev.outcome, ev.pane, ev.callsign)
end)
muster.on('pane.facts', function(ev)
  local made = muster.pane.new{ operation = 'reviewer', command = { 'acc', '--model', 'big one' },
    directory = '/work', env = { DEBUG = '1' }, name = 'reviewer', helper_of = 'otter',
    machine = 'devenv', quiet = false, expect = { session = 's1' } }
  print(made.outcome, made.pane, made.callsign, made.already)
end)
";

#[test]
fn a_new_pane_is_asked_for_once_and_its_ending_names_the_pane_it_made() {
    let mut bench = Bench::running(MAKES);
    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(
        asked(&bench),
        [Intent::New {
            machine: Some("devenv".into()),
            run: Some("acc --model 'big one'".into()),
            directory: Some("/work".into()),
            env: [("DEBUG".to_string(), "1".to_string())].into(),
            name: Some("reviewer".into()),
            helper_of: Some("id-otter".into()),
            hidden: false,
            quiet: Some(false),
            guards: Guards {
                expect: Expect { session: Some(Want::Is("s1".into())), ..Expect::default() },
                ..Guards::default()
            },
        }],
        "{:?}",
        errors(&bench)
    );
    bench.finish(
        1,
        Ending::done().with(Detail::Made { pane: "id-heron".into(), callsign: "heron".into() }),
    );
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(
        bench.printed(),
        [
            "nil\tnil\tnil\tnil",
            "nil\tnil\tnil\tnil",
            "ended\tnew\tdone\tid-heron\theron",
            "done\tid-heron\theron\ttrue",
        ]
    );
}

#[test]
fn a_new_pane_needs_an_operation_and_one_way_to_say_its_command() {
    let mut bench = Bench::running(
        "local function raised(f, ...) local ok, problem = pcall(f, ...) return tostring(problem) end
         muster.action('wrong', { title = 'Wrong' }, function()
           return table.concat({
             raised(muster.pane.new, { run = 'ls' }),
             raised(muster.pane.new, { operation = 'a', run = 'ls', command = { 'ls' } }),
             raised(muster.pane.new, { operation = 'a', expect = { session = 's1' } }),
             raised(muster.pane.new, { operation = 'a', cwd = '/work' }),
           }, '\\n')
         end)",
    );
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let said: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(said.len(), 4, "{outcome:?}");
    assert!(said[0].contains("muster.pane.new: `operation` is required"), "{said:?}");
    assert!(said[1].contains("give one of them"), "{said:?}");
    assert!(said[2].contains("a guard on a pane needs a pane"), "{said:?}");
    assert!(said[3].contains("`cwd` is not an option it takes"), "{said:?}");
    assert!(asked(&bench).is_empty());
}
