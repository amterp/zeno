//! The verbs under `muster.pane` and `muster.canvas`: each reaches the host as its intent, under the operation and
//! the guards every verb takes.

use muster_lua::host::{Beside, CanvasDocument, CanvasRead, CanvasText, Guards, Intent, Side};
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

const DRAWS: &str = "
muster.on('intent.ended', function(ev)
  print('ended', ev.intent, ev.outcome, ev.pane, ev.callsign, ev.revision)
end)
muster.on('pane.facts', function(ev)
  local opened = muster.canvas.open{ operation = 'report', kind = 'markdown', body = '# Hi',
    title = 'Report', name = 'report', beside = 'otter', side = 'right', ratio = 0.6 }
  if opened.pane then
    local written = muster.canvas.write(opened.pane,
      { operation = 'report-2', kind = 'html', body = '<p>done</p>' })
    print(opened.revision, written.revision)
  end
end)
";

#[test]
fn a_canvas_is_opened_once_and_written_and_each_ending_carries_its_revision() {
    let mut bench = Bench::running(DRAWS);
    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    let open = Intent::CanvasOpen {
        name: Some("report".into()),
        document: CanvasDocument {
            kind: CanvasText::Markdown,
            body: "# Hi".into(),
            title: "Report".into(),
        },
        beside: Some(Beside {
            pane: "id-otter".into(),
            side: Some(Side::Right),
            ratio_percent: Some(60),
        }),
        guards: Guards::default(),
    };
    assert_eq!(asked(&bench), std::slice::from_ref(&open), "{:?}", errors(&bench));
    bench.finish(
        1,
        Ending::done().with(Detail::MadeCanvas {
            pane: "id-heron".into(),
            callsign: "heron".into(),
            revision: 1,
        }),
    );
    bench.facts(&otter, serde_json::json!({}));
    let write = Intent::CanvasWrite {
        pane: "id-heron".into(),
        document: CanvasDocument {
            kind: CanvasText::Html,
            body: "<p>done</p>".into(),
            title: String::new(),
        },
        guards: Guards::default(),
    };
    assert_eq!(asked(&bench), [open, write], "{:?}", errors(&bench));
    bench.finish(2, Ending::done().with(Detail::CanvasWritten { revision: 2 }));
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(
        bench.printed(),
        [
            "ended\tcanvas_open\tdone\tid-heron\theron\t1",
            "1\tnil",
            "ended\tcanvas_write\tdone\tid-heron\tnil\t2",
            "1\t2",
        ]
    );
}

#[test]
fn a_canvas_call_that_cannot_be_carried_out_raises_before_anything_is_asked() {
    let mut bench = Bench::running(
        "local function raised(f, ...) local ok, problem = pcall(f, ...) return tostring(problem) end
         muster.action('wrong', { title = 'Wrong' }, function()
           local doc = { kind = 'markdown', body = 'x' }
           local function with(more)
             local opts = { operation = 'a', kind = 'markdown', body = 'x' }
             for key, value in pairs(more) do opts[key] = value end
             return opts
           end
           return table.concat({
             raised(muster.canvas.open, doc),
             raised(muster.canvas.open, with{ kind = 'image' }),
             raised(muster.canvas.open, with{ body = string.rep('x', 4 * 1024 * 1024 + 1) }),
             raised(muster.canvas.open, with{ side = 'left' }),
             raised(muster.canvas.open, with{ beside = 'otter', ratio = 2 }),
             raised(muster.canvas.write, 'otter', { kind = 'markdown' }),
           }, '\\n')
         end)",
    );
    bench.pane("otter");
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let said: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(said.len(), 6, "{outcome:?}");
    assert!(said[0].contains("muster.canvas.open: `operation` is required"), "{said:?}");
    assert!(said[1].contains("`kind` must be \"markdown\" or \"html\""), "{said:?}");
    assert!(said[2].contains("or 4194304 bytes of text"), "{said:?}");
    assert!(said[3].contains("`side` and `ratio` say how to split `beside`"), "{said:?}");
    assert!(said[4].contains("`ratio` must be a number between 0 and 1"), "{said:?}");
    assert!(said[5].contains("muster.canvas.write: `body` is required"), "{said:?}");
    assert!(asked(&bench).is_empty());
}

#[test]
fn a_canvas_is_read_with_its_revision_and_a_pane_with_none_gives_a_reason() {
    let mut bench = Bench::running(
        "muster.action('read', { title = 'Read' }, function()
           local doc = muster.canvas.read('otter')
           local none, why = muster.canvas.read('heron')
           return table.concat({ doc.revision, doc.kind, doc.body, doc.title, tostring(none), why },
             '|')
         end)",
    );
    let otter = bench.pane("otter");
    bench.pane("heron");
    bench.host.recorded().canvases.insert(
        otter.id.clone(),
        CanvasRead {
            revision: 3,
            kind: "markdown",
            body: b"# Hi".to_vec(),
            image_type: String::new(),
            title: "Report".into(),
        },
    );
    let outcome = bench.runtime.run_action("subject.read", &Call::from(Caller::Cli));
    assert_eq!(outcome.stdout.trim(), "3|markdown|# Hi|Report|nil|no_pane", "{outcome:?}");
}

#[test]
fn workspace_calls_submit_typed_intents_and_resume_with_the_created_ids() {
    use muster_lua::runtime::{Outcome, Ran};
    use muster_lua::workspace::Change;

    let mut bench = Bench::running(
        r#"
muster.on('pane.opened', function(ev)
  muster.pane.focus(ev.pane)
  muster.pane.move(ev.pane, {tab = 'second', split = 'left'})
  muster.tab.focus('second', {expect = { session = 'a-session' }})
  muster.tab.reorder('second', {after = 'first'})
  muster.tab.rename('second', 'Session')
  muster.tab.color('second', 'blue')
  muster.tab.zoom('second', {ev.pane, 'extra'})
  muster.tab.unzoom('second')
  muster.tab.close('second')
end)
muster.on('intent.ended', function(ev)
  if ev.intent == 'tab.new' then print(ev.pane, ev.tab) end
end)
muster.action('make', {title = 'Make a tab'}, function()
  local made = muster.tab.new{window = 'window-2', operation = 'make', await = true}
  return made.tab .. ' ' .. made.pane
end)
"#,
    );
    bench.pane("otter");
    assert_eq!(errors(&bench), Vec::<String>::new());
    let run = bench.runtime.start_action("subject.make", &Call::from(Caller::Cli));
    let Ran::Waits(run) = run else { panic!("tab creation did not wait: {run:?}") };
    let intents = asked(&bench);
    let words: Vec<_> = intents.iter().map(Intent::name).collect();
    assert_eq!(
        words,
        [
            "pane.focus",
            "pane.move",
            "tab.focus",
            "tab.reorder",
            "tab.rename",
            "tab.color",
            "tab.zoom",
            "tab.unzoom",
            "tab.close",
            "tab.new",
        ]
    );
    assert!(matches!(&intents[1], Intent::Workspace { change: Change::PaneMove {
        pane, tab: Some(tab), split: Some(split), .. }, ..
    } if pane == "id-otter" && tab == "second" && split == "left"));
    assert!(
        matches!(intents[2].guards().expect.session, Some(Want::Is(ref session)) if session == "a-session")
    );
    bench.finish(
        10,
        Ending::done().with(Detail::MadeTab {
            tab: "t-new".into(),
            pane: "p-new".into(),
            callsign: "rabbit".into(),
        }),
    );
    let ending = Outcome { stdout: "t-new p-new".into(), ..Outcome::default() };
    assert_eq!(bench.runtime.take_finished(), [(run, Ran::Done(ending))]);
    assert_eq!(bench.printed(), ["p-new\tt-new"]);
}

#[test]
fn window_calls_submit_intents_and_creation_returns_the_window_id() {
    use muster_lua::runtime::{Outcome, Ran};
    use muster_lua::workspace::Change;

    let mut bench = Bench::running(
        r#"
muster.on('pane.opened', function()
  muster.window.close('window-1')
  muster.window.focus('window-2')
  muster.window.set_frame('window-2', {x = -40, y = 60, w = 1200, h = 850}, {display = 'side'})
end)
muster.on('intent.ended', function(ev)
  if ev.intent == 'window.new' then print(ev.window) end
end)
muster.action('make', {title = 'Make a window'}, function()
  local made = muster.window.new{tab = 'second', operation = 'make', await = true}
  return made.window
end)
"#,
    );
    bench.pane("otter");
    assert_eq!(errors(&bench), Vec::<String>::new());
    let Ran::Waits(run) = bench.runtime.start_action("subject.make", &Call::from(Caller::Cli))
    else {
        panic!("window creation did not wait");
    };
    let intents = asked(&bench);
    let words: Vec<_> = intents.iter().map(Intent::name).collect();
    assert_eq!(words, ["window.close", "window.focus", "window.set_frame", "window.new"]);
    let Intent::Workspace { change: Change::WindowSetFrame { frame, display, .. }, .. } =
        &intents[2]
    else {
        panic!("no typed frame");
    };
    assert_eq!(frame.x_points.to_bits(), (-40.0_f64).to_bits());
    assert_eq!(display.as_deref(), Some("side"));
    bench.finish(4, Ending::done().with(Detail::MadeWindow { window: "window-3".into() }));
    let ending = Outcome { stdout: "window-3".into(), ..Outcome::default() };
    assert_eq!(bench.runtime.take_finished(), [(run, Ran::Done(ending))]);
    assert_eq!(bench.printed(), ["window-3"]);
}
