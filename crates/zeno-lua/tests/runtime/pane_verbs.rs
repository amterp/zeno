//! The verbs under `zeno.pane` and `zeno.canvas`: each reaches the host as its intent, under the operation and
//! the guards every verb takes.

use std::collections::BTreeMap;
use std::time::Duration;

use zeno_lua::host::{
    Adoptees, Beside, CanvasDocument, CanvasDocumentKind, CanvasImageType, CanvasRead,
    CanvasScreenshot, CanvasScrolled, Guards, Intent, Kind, NewPaneType, Side,
};
use zeno_lua::runtime::{Call, Caller};
use zeno_lua::testing::{FixtureGroup, FixturePane as Pane, GroupLog, PaneRows};
use zeno_verbs::{Detail, Ending, Expect, Reason, Unless, Want};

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
        "zeno.on('pane.opened', function(ev) \
           local pane = zeno.pane(ev.pane) \
           zeno.pane.rename(pane, 'reviewer') \
           zeno.pane.rename(ev.pane, nil, { operation = 'unname' }) \
           zeno.pane.color('otter', '#a42e80', { expect = { session = 's1' } }) \
           zeno.pane.color(pane) \
           zeno.pane.quiet(pane, true, { unless = { 'holding' } }) \
           zeno.pane.quiet(pane, false) \
           zeno.pane.mark_unread(pane) \
           zeno.pane.mark_seen(pane) \
           zeno.pane.hide(pane) \
           zeno.pane.show(pane) \
           zeno.pane.call(pane, 'open', { path = '/a' }) \
           zeno.pane.call(pane, 'reload') \
         end)",
    );
    bench.pane("otter");
    let pane = || "id-otter".to_string();
    let any = Guards::default;
    let called = |method: &str, args: serde_json::Value| Intent::Call {
        pane: pane(),
        method: method.into(),
        args: args.as_object().unwrap().clone(),
        caller: None,
        through: Vec::new(),
        guards: any(),
    };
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
            called("open", serde_json::json!({ "path": "/a" })),
            called("reload", serde_json::json!({})),
        ]
    );
}

const NAMES: &str = "
zeno.on('intent.ended', function(ev)
  print('ended', ev.intent, ev.operation, ev.outcome, ev.reason)
end)
zeno.on('pane.facts', function(ev)
  local name = zeno.pane.rename(ev.pane, 'reviewer', { operation = ev.operation or 'name' })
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
fn what_a_method_returned_is_in_the_intent_and_its_ending() {
    let mut bench = Bench::running(
        "zeno.on('intent.ended', function(ev) print(ev.pane, ev.result.lines[2], ev.revision) end)
         zeno.on('pane.facts', function(ev)
           local read = zeno.pane.call(ev.pane, 'read', {}, { operation = 'read' })
           print(read.pane, read.outcome, read.result and read.result.lines[2])
           print(zeno.pane.call(ev.pane, 'write', {}, { operation = 'read' }).reason)
         end)",
    );
    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    let (result, revision) = (serde_json::json!({ "lines": [1, 2] }), "a.4".to_string());
    bench.finish(1, Ending::done().with(Detail::Returned { result, revision }));
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(
        bench.printed(),
        [
            "id-otter\tnil\tnil",
            "operation_reused",
            "id-otter\t2\ta.4",
            "id-otter\tdone\t2",
            "operation_reused",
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
         zeno.action('wrong', { title = 'Wrong' }, function()
           return table.concat({
             raised(zeno.pane.quiet, 'otter'),
             raised(zeno.pane.rename, 'otter', 7),
             raised(zeno.pane.hide, 'otter', { unless = { 'pending' } }),
             raised(zeno.pane.show, nil),
             raised(function() zeno.pane.later = 1 end),
             raised(zeno.pane.call, 'otter', 'open', { text = ('x'):rep(70000) }),
             raised(zeno.pane.call_latest, 'otter', 'open', { text = ('x'):rep(70000) }),
             tostring(zeno.pane('otter').callsign),
           }, '\\n')
         end)",
    );
    bench.pane("otter");
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let said: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(said.len(), 8, "{outcome:?}");
    assert!(said[0].contains("zeno.pane.quiet: say true or false after the pane"), "{said:?}");
    assert!(said[1].contains("`name` must be a string"), "{said:?}");
    assert!(said[2].contains("it takes no `pending` guard"), "{said:?}");
    assert!(said[3].contains("zeno.pane.show: expected a pane"), "{said:?}");
    assert!(said[4].contains("zeno.pane is read-only"), "{said:?}");
    assert!(said[5].contains("zeno.pane.call: what the method is given is 70"), "{said:?}");
    assert!(said[6].contains("zeno.pane.call_latest: what the method is given is 70"), "{said:?}");
    assert_eq!(said[7], "otter");
    assert!(asked(&bench).is_empty());
}

const RESTARTS: &str = "
zeno.on('intent.ended', function(ev)
  print('ended', ev.outcome, ev.program, ev.killed, ev.typed)
end)
zeno.on('pane.facts', function(ev)
  local restart = zeno.pane.restart(ev.pane, { operation = 'again', env = { DEBUG = '1' } })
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
        "zeno.on('pane.opened', function(ev) \
           zeno.pane.restart(ev.pane, { env = { 'DEBUG=1' } }) \
         end)",
    );
    bench.pane("otter");
    assert!(asked(&bench).is_empty());
    let errors = errors(&bench);
    assert!(errors[0].contains("`env` must be a table of strings by name"), "{errors:?}");
}

#[test]
fn a_reopen_names_the_closed_pane_as_it_was_given_and_takes_no_guard() {
    let mut bench = Bench::running(
        "zeno.on('intent.ended', function(ev) print(ev.intent, ev.outcome, ev.pane, ev.callsign) end)
         zeno.on('pane.facts', function(ev)
           zeno.pane.reopen('otter', { operation = 'back', machine = 'devenv', focus = true })
           print(pcall(zeno.pane.reopen, 'otter', { unless = { 'holding' } }))
         end)",
    );
    // An open pane holds the callsign the closed one had.
    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    assert_eq!(
        asked(&bench),
        [Intent::Reopen {
            pane: "otter".into(),
            machine: Some("devenv".into()),
            focus: true,
            guards: Guards::default(),
        }],
        "{:?}",
        errors(&bench)
    );
    bench.finish(
        1,
        Ending::done().with(Detail::Made { pane: "id-heron".into(), callsign: "heron".into() }),
    );
    let printed = bench.printed();
    assert!(printed[0].contains("it takes no `holding` guard"), "{printed:?}");
    assert_eq!(printed[1], "reopen\tdone\tid-heron\theron");
}

#[test]
fn a_closed_pane_with_no_directory_has_none_in_lua() {
    let mut bench = Bench::running(
        "zeno.on('resync', function()
           for _, row in ipairs(zeno.pane.reopenable()) do print(row.pane, row.directory) end
         end)",
    );
    let shell = bench.pane_like(Pane {
        callsign: "shell".into(),
        directory: "/work".into(),
        ..Pane::default()
    });
    let page = bench.pane_like(Pane { callsign: "page".into(), ..Pane::default() });
    bench.close(&page);
    bench.advance(Duration::from_secs(1));
    bench.close(&shell);
    bench.tell(Kind::Resync);
    assert_eq!(bench.printed(), ["id-shell\t/work", "id-page\tnil"]);
}

#[test]
fn closed_panes_read_newest_first_and_a_reopen_goes_to_the_daemon_one_names() {
    let mut bench = Bench::running(
        "zeno.on('resync', function()
           for _, row in ipairs(zeno.pane.reopenable()) do
             print(row.pane, row.callsign, row.owned, row.parent, pcall(function() row.pane = 1 end))
           end
           local last = zeno.pane.reopenable()[1]
           zeno.pane.reopen(last, { operation = 'there' })
           zeno.pane.reopen(last, { operation = 'elsewhere', machine = 'devenv' })
         end)",
    );
    let first = bench.pane("first");
    let linked = bench.pane_like(Pane {
        callsign: "linked".into(),
        owned: false,
        parent: Some("id-first".into()),
        ..Pane::default()
    });
    bench.close(&first);
    bench.advance(Duration::from_secs(1));
    bench.close(&linked);
    let daemon = linked.project().unwrap().record.source.unwrap().daemon;
    bench.tell(Kind::Resync);

    let printed = bench.printed();
    assert!(printed[0].starts_with("id-linked\tlinked\tfalse\tid-first\tfalse"), "{printed:?}");
    assert!(printed[1].starts_with("id-first\tfirst\ttrue\tnil\tfalse"), "{printed:?}");
    let machines: Vec<_> = asked(&bench)
        .into_iter()
        .map(|intent| match intent {
            Intent::Reopen { pane, machine, .. } => (pane, machine.unwrap()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(machines, [("id-linked".into(), daemon), ("id-linked".into(), "devenv".into())]);
}

#[test]
fn an_adoption_names_one_helper_or_every_helper_of_a_pane() {
    let mut bench = Bench::running(
        "zeno.on('intent.ended', function(ev)
           print(ev.intent, ev.outcome, ev.pane, table.concat(ev.helpers, ','))
         end)
         zeno.on('pane.facts', function(ev)
           zeno.pane.adopt('otter', 'heron', { operation = 'one', expect = { session = 's1' } })
           zeno.pane.adopt({ helpers_of = zeno.pane('heron') }, 'otter', { operation = 'all' })
           zeno.pane.adopt({ helpers_of = 'gone' }, 'heron', { operation = 'closed' })
           print(pcall(zeno.pane.adopt, { helpers_of = 'heron' }, 'otter', { unless = { 'holding' } }))
           print(pcall(zeno.pane.adopt, 'otter'))
           print(zeno.intent('one').pane, zeno.intent('all').pane)
         end)",
    );
    let (otter, heron) = (bench.pane("otter"), bench.pane("heron"));
    bench.facts(&otter, serde_json::json!({}));
    let (otter, heron) = (otter.id, heron.id);
    let adopt = |whom, parent: &str, guards| Intent::Adopt { whom, parent: parent.into(), guards };
    let guarded = Guards {
        expect: Expect { session: Some(Want::Is("s1".into())), ..Expect::default() },
        ..Guards::default()
    };
    assert_eq!(
        asked(&bench),
        [
            adopt(Adoptees::Pane(otter.clone()), &heron, guarded),
            adopt(Adoptees::HelpersOf(heron.clone()), &otter, Guards::default()),
            adopt(Adoptees::HelpersOf("gone".into()), &heron, Guards::default()),
        ],
        "{:?}",
        errors(&bench)
    );
    let helpers = |ids: &[&str]| {
        let helpers = ids.iter().map(|id| (*id).to_string()).collect();
        Ending::done().with(Detail::Adopted { helpers })
    };
    bench.finish(1, helpers(&[&otter]));
    bench.finish(2, helpers(&["h1", "h2"]));
    let printed = bench.printed();
    assert!(printed[0].contains("a guard on a pane needs a pane"), "{printed:?}");
    assert!(printed[1].contains("zeno.pane.adopt: expected a pane"), "{printed:?}");
    assert_eq!(printed[2], format!("{otter}\tnil"));
    assert_eq!(printed[3], format!("adopt\tdone\t{otter}\t{otter}"));
    assert_eq!(printed[4], "adopt\tdone\tnil\th1,h2");
}

const MAKES: &str = "
zeno.on('intent.ended', function(ev)
  print('ended', ev.intent, ev.outcome, ev.pane, ev.callsign)
end)
zeno.on('pane.facts', function(ev)
  local made = zeno.pane.new{ operation = 'reviewer', command = { 'acc', '--model', 'big one' },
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
            pane: None,
            typed: NewPaneType::default(),
            show_in_sidebar: None,
            machine: Some("devenv".into()),
            run: Some("acc --model 'big one'".into()),
            directory: Some("/work".into()),
            env: [("DEBUG".to_string(), "1".to_string())].into(),
            name: Some("reviewer".into()),
            helper_of: Some("id-otter".into()),
            hidden: false,
            quiet: Some(false),
            placement: None,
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
         zeno.action('wrong', { title = 'Wrong' }, function()
           return table.concat({
             raised(zeno.pane.new, { run = 'ls' }),
             raised(zeno.pane.new, { operation = 'a', run = 'ls', command = { 'ls' } }),
             raised(zeno.pane.new, { operation = 'a', expect = { session = 's1' } }),
             raised(zeno.pane.new, { operation = 'a', cwd = '/work' }),
           }, '\\n')
         end)",
    );
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let said: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(said.len(), 4, "{outcome:?}");
    assert!(said[0].contains("zeno.pane.new: `operation` is required"), "{said:?}");
    assert!(said[1].contains("give one of them"), "{said:?}");
    assert!(said[2].contains("a guard on a pane needs a pane"), "{said:?}");
    assert!(said[3].contains("`cwd` is not an option it takes"), "{said:?}");
    assert!(asked(&bench).is_empty());
}

const DRAWS: &str = "
zeno.on('intent.ended', function(ev)
  print('ended', ev.intent, ev.outcome, ev.pane, ev.callsign, ev.revision)
end)
zeno.on('pane.facts', function(ev)
  local opened = zeno.canvas.open{ operation = 'report', kind = 'markdown', body = '# Hi',
    title = 'Report', name = 'report', beside = 'otter', side = 'right', ratio = 0.6 }
  if opened.pane then
    local written = zeno.canvas.write(opened.pane,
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
        show_in_sidebar: None,
        name: Some("report".into()),
        document: CanvasDocument {
            kind: CanvasDocumentKind::Markdown,
            bytes: "# Hi".into(),
            title: "Report".into(),
            daemon: String::new(),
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
            kind: CanvasDocumentKind::Html,
            bytes: "<p>done</p>".into(),
            title: String::new(),
            daemon: String::new(),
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
fn a_raw_send_reaches_the_host_with_what_it_types_and_its_guards() {
    let mut bench = Bench::running(
        "zeno.on('pane.opened', function(ev)
           zeno.pane.send(ev.pane, { text = 'ls', enter = true })
           zeno.pane.send('otter', { keys = { 'down', 'ctrl+c' }, append = true, confirm = true,
             force = true, unless = { 'pending', 'holding' } })
         end)
         zeno.action('wrong', { title = 'Wrong' }, function()
           local function raised(opts)
             return tostring(select(2, pcall(zeno.pane.send, 'otter', opts)))
           end
           return raised{ keys = 'esc' } .. '\\n' .. raised{ text = 'x', key = 'esc' }
         end)",
    );
    bench.pane("otter");
    assert_eq!(errors(&bench), Vec::<String>::new());
    let send = |text: &str, keys: &[&str], enter, more, unless| Intent::Send {
        pane: "id-otter".into(),
        text: text.into(),
        keys: keys.iter().map(ToString::to_string).collect(),
        enter,
        append: more,
        confirm: more,
        force: more,
        guards: Guards { unless, ..Guards::default() },
    };
    assert_eq!(
        asked(&bench),
        [
            send("ls", &[], true, false, vec![]),
            send("", &["down", "ctrl+c"], false, true, vec![Unless::Pending, Unless::Holding]),
        ]
    );
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let said: Vec<&str> = outcome.stdout.lines().collect();
    assert!(said[0].contains("`keys` must be a list of strings"), "{said:?}");
    assert!(said[1].contains("`key` is not an option it takes"), "{said:?}");
}

#[test]
fn a_canvas_call_that_cannot_be_carried_out_raises_before_anything_is_asked() {
    let mut bench = Bench::running(
        "local function raised(f, ...) local ok, problem = pcall(f, ...) return tostring(problem) end
         zeno.action('wrong', { title = 'Wrong' }, function()
           local doc = { kind = 'markdown', body = 'x' }
           local function with(more)
             local opts = { operation = 'a', kind = 'markdown', body = 'x' }
             for key, value in pairs(more) do opts[key] = value end
             return opts
           end
           return table.concat({
             raised(zeno.canvas.open, doc),
             raised(zeno.canvas.open, with{ kind = 'image' }),
             raised(zeno.canvas.open, with{ body = string.rep('x', 4 * 1024 * 1024 + 1) }),
             raised(zeno.canvas.open, with{ side = 'left' }),
             raised(zeno.canvas.open, with{ beside = 'otter', ratio = 2 }),
             raised(zeno.canvas.write, 'otter', { kind = 'markdown' }),
             raised(zeno.canvas.open, with{ kind = 'gif' }),
             raised(zeno.canvas.open, with{ kind = 'image', image_type = 'image/tiff' }),
             raised(zeno.canvas.open, with{ kind = 'url', url = 'https://example.com' }),
             raised(zeno.canvas.write, 'otter', { kind = 'url' }),
             raised(zeno.canvas.open, with{ url = 'https://example.com' }),
             raised(zeno.canvas.open, with{ body = '\\xff' }),
             raised(zeno.canvas.open, with{ title = 'a', kind = 'image', image_type = 'image/png',
               body = string.rep('\\xff', 4 * 1024 * 1024) }),
           }, '\\n')
         end)",
    );
    bench.pane("otter");
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let said: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(said.len(), 13, "{outcome:?}");
    assert!(said[0].contains("zeno.canvas.open: `operation` is required"), "{said:?}");
    assert!(said[1].contains("`image_type` is required"), "{said:?}");
    assert!(said[2].contains("or 4194304 bytes of text"), "{said:?}");
    assert!(said[3].contains("`side` and `ratio` say how to split `beside`"), "{said:?}");
    assert!(said[4].contains("`ratio` must be a number between 0 and 1"), "{said:?}");
    assert!(said[5].contains("zeno.canvas.write: `body` is required"), "{said:?}");
    assert!(said[6].contains("`kind` must be \"markdown\", \"html\", \"image\" or"), "{said:?}");
    assert!(said[7].contains("`image_type` must be \"image/png\""), "{said:?}");
    assert!(said[8].contains("takes its address as `url`, and no `body`"), "{said:?}");
    assert!(said[9].contains("zeno.canvas.write: `url` is required"), "{said:?}");
    assert!(said[10].contains("`url` is not an option it takes"), "{said:?}");
    assert!(said[11].contains("`body` must be UTF-8 text"), "{said:?}");
    assert!(said[12].contains("or 4194304 bytes of text"), "{said:?}");
    assert!(asked(&bench).is_empty());
}

#[test]
fn a_canvas_can_hold_a_web_page_or_an_images_bytes() {
    let mut bench = Bench::running(
        "zeno.action('draw', { title = 'Draw' }, function()
           zeno.canvas.open{ operation = 'page', kind = 'url', url = 'https://example.com/a',
             daemon = 'd2' }
           zeno.canvas.write('otter', { kind = 'image', image_type = 'image/png',
             body = '\\x89PNG\\r\\n\\x1a\\n\\xff\\0' })
         end)",
    );
    bench.pane("otter");
    let outcome = bench.runtime.run_action("subject.draw", &Call::from(Caller::Cli));
    let page = Intent::CanvasOpen {
        show_in_sidebar: None,
        name: None,
        document: CanvasDocument {
            kind: CanvasDocumentKind::Url,
            bytes: b"https://example.com/a".to_vec(),
            title: String::new(),
            daemon: "d2".into(),
        },
        beside: None,
        guards: Guards::default(),
    };
    let image = Intent::CanvasWrite {
        pane: "id-otter".into(),
        document: CanvasDocument {
            kind: CanvasDocumentKind::Image(CanvasImageType::Png),
            bytes: b"\x89PNG\r\n\x1a\n\xff\0".to_vec(),
            title: String::new(),
            daemon: String::new(),
        },
        guards: Guards::default(),
    };
    assert_eq!(asked(&bench), [page, image], "{outcome:?}");
}

#[test]
fn a_canvas_is_read_with_its_revision_and_a_pane_with_none_gives_a_reason() {
    let mut bench = Bench::running(
        "zeno.action('read', { title = 'Read' }, function()
           local doc = zeno.canvas.read('otter')
           local none, why = zeno.canvas.read('heron')
           local _, gone = zeno.canvas.read('closed')
           return table.concat({ doc.revision, doc.kind, doc.body, doc.title, tostring(none), why,
             gone }, '|')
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
            script_errors: None,
            daemon: String::new(),
        },
    );
    let outcome = bench.runtime.run_action("subject.read", &Call::from(Caller::Cli));
    assert_eq!(outcome.stdout.trim(), "3|markdown|# Hi|Report|nil|cannot|no_pane", "{outcome:?}");
}

#[test]
fn a_canvas_scrolls_to_a_place_or_by_pages_and_says_where_it_is() {
    let mut bench = Bench::running(
        "zeno.action('scroll', { title = 'Scroll' }, function()
           local at = zeno.canvas.scroll('otter', { to = '#results' })
           zeno.canvas.scroll('otter', { to = 1200 })
           zeno.canvas.scroll('otter', { by = -0.5 })
           zeno.canvas.scroll('otter', { by = 2 })
           local _, neither = zeno.canvas.scroll('otter')
           local _, both = zeno.canvas.scroll('otter', { to = 'top', by = 1 })
           local _, away = zeno.canvas.scroll('heron', { to = 'top' })
           local typo = pcall(zeno.canvas.scroll, 'otter', { too = 'top' })
           return table.concat({ at.y_css_px, at.height_css_px, at.visible_css_px, neither, both,
             away, tostring(typo) }, '|')
         end)",
    );
    let otter = bench.pane("otter").id.clone();
    bench.pane("heron");
    bench.host.recorded().canvas_positions.insert(
        otter.clone(),
        CanvasScrolled { y_css_px: 1200.0, height_css_px: 5020.0, visible_css_px: 700.0 },
    );
    let outcome = bench.runtime.run_action("subject.scroll", &Call::from(Caller::Cli));
    assert_eq!(
        outcome.stdout.trim(),
        "1200.0|5020.0|700.0|invalid|invalid|needs_window|false",
        "{outcome:?}"
    );
    let asked = |to: &str, by| (otter.clone(), to.to_string(), by);
    assert_eq!(
        bench.host.recorded().canvas_scrolls,
        [asked("#results", None), asked("1200", None), asked("", Some(-0.5)), asked("", Some(2.0))]
    );
}

#[test]
fn a_canvas_screenshot_hands_back_the_png_and_its_size_or_a_reason() {
    let mut bench = Bench::running(
        "zeno.action('shoot', { title = 'Shoot' }, function()
           local shot = zeno.canvas.screenshot('otter')
           local none, why = zeno.canvas.screenshot('heron')
           local kept = pcall(function() shot.png = 'x' end)
           local whole = zeno.canvas.screenshot('otter', { full_page = true })
           local _, unknown = pcall(zeno.canvas.screenshot, 'otter', { fullpage = true })
           return table.concat({ #shot.png, shot.png:sub(2, 4), shot.width_px, shot.height_px,
             tostring(none), why, tostring(kept), whole.height_px,
             tostring(unknown:find('no option fullpage') ~= nil) }, '|')
         end)
         zeno.action('large', { title = 'Large' }, function()
           local shot, why = zeno.canvas.screenshot('otter')
           return tostring(shot) .. '|' .. why
         end)",
    );
    let otter = bench.pane("otter");
    bench.pane("heron");
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bench.host.recorded().canvas_screenshots.insert(
        otter.id.clone(),
        CanvasScreenshot { png: png.clone(), width_px: 800, height_px: 600 },
    );
    bench.host.recorded().canvas_full_pages.insert(
        otter.id.clone(),
        CanvasScreenshot { png: png.clone(), width_px: 800, height_px: 9000 },
    );
    let outcome = bench.runtime.run_action("subject.shoot", &Call::from(Caller::Cli));
    assert_eq!(
        outcome.stdout.trim(),
        format!("{}|PNG|800|600|nil|needs_window|false|9000|true", png.len()),
        "{outcome:?}"
    );

    // A picture can be more than a plugin's memory holds, which is a reason rather than the
    // plugin stopped.
    let large = [png.as_slice(), &vec![0; bench.runtime.limits().memory_bytes]].concat();
    bench
        .host
        .recorded()
        .canvas_screenshots
        .insert(otter.id.clone(), CanvasScreenshot { png: large, width_px: 4000, height_px: 4000 });
    let outcome = bench.runtime.run_action("subject.large", &Call::from(Caller::Cli));
    assert_eq!(outcome.stdout.trim(), "nil|cannot", "{outcome:?}");
}

#[test]
fn a_window_screenshot_hands_back_the_png_and_its_size_or_a_reason() {
    let mut bench = Bench::running(
        "zeno.action('shoot', { title = 'Shoot' }, function()
           local shot = zeno.window.screenshot('window-1')
           local none, why = zeno.window.screenshot('window-2')
           local unnamed = pcall(zeno.window.screenshot)
           return table.concat({ shot.png:sub(2, 4), shot.width_px, shot.height_px,
             shot.width_points, shot.height_points, tostring(none), why, tostring(unnamed) }, '|')
         end)",
    );
    bench.host.recorded().window_screenshots.insert(
        "window-1".into(),
        zeno_lua::host::WindowScreenshot {
            png: b"\x89PNG\r\n\x1a\n".to_vec(),
            width_px: 1600,
            height_px: 1200,
            width_points: 800.5,
            height_points: 600.5,
        },
    );
    let outcome = bench.runtime.run_action("subject.shoot", &Call::from(Caller::Cli));
    assert_eq!(
        outcome.stdout.trim(),
        "PNG|1600|1200|800.5|600.5|nil|needs_window|false",
        "{outcome:?}"
    );
}

#[test]
fn a_canvas_read_returns_the_stored_url_or_the_html_script_report() {
    use zeno_core::canvas::{ScriptError, ScriptErrorKind, ScriptErrors};

    let mut bench = Bench::running(
        r#"
zeno.action('read', { title = 'Read' }, function()
  local web = zeno.canvas.read('otter')
  assert(web.kind == "url" and web.url == "https://example.com/?test=1")
  assert(web.url == web.body and web.script_errors == nil)
  local html = zeno.canvas.read('heron')
  assert(html.url == nil and html.script_errors_truncated)
  local errors = html.script_errors
  assert(#errors == 1)
  local err = errors[1]
  return table.concat({ err.kind, err.message, err.line, err.column, err.source }, '|')
end)
"#,
    );
    let web = bench.pane("otter");
    let html = bench.pane("heron");
    let mut recorded = bench.host.recorded();
    recorded.canvases.insert(
        web.id.clone(),
        CanvasRead {
            kind: "url",
            body: b"https://example.com/?test=1".to_vec(),
            title: "Web".into(),
            revision: 1,
            image_type: String::new(),
            script_errors: None,
            daemon: String::new(),
        },
    );
    recorded.canvases.insert(
        html.id.clone(),
        CanvasRead {
            kind: "html",
            body: b"<script>Promise.reject('missing')</script>".to_vec(),
            title: "Page".into(),
            revision: 1,
            image_type: String::new(),
            script_errors: Some(ScriptErrors {
                errors: vec![ScriptError {
                    kind: ScriptErrorKind::Rejection,
                    message: "missing".into(),
                    line: 1,
                    column: 17,
                    source: "https://example.com/app.js".into(),
                }],
                truncated: true,
            }),
            daemon: String::new(),
        },
    );
    drop(recorded);
    let outcome = bench.runtime.run_action("subject.read", &Call::from(Caller::Cli));
    assert_eq!(
        outcome.stdout.trim(),
        "rejection|missing|1|17|https://example.com/app.js",
        "{outcome:?}",
    );
}

#[test]
fn workspace_calls_submit_typed_intents_and_resume_with_the_created_ids() {
    use zeno_lua::runtime::{Outcome, Ran};
    use zeno_lua::workspace::Change;

    let mut bench = Bench::running(
        r"
zeno.on('pane.opened', function(ev)
  zeno.pane.focus(ev.pane)
  zeno.pane.move(ev.pane, {tab = 'second', split = 'left'})
  zeno.tab.focus('second', {expect = { session = 'a-session' }})
  zeno.tab.reorder('second', {after = 'first'})
  zeno.tab.rename('second', 'Session')
  zeno.tab.color('second', 'blue')
  zeno.tab.zoom('second', {ev.pane, 'extra'})
  zeno.tab.unzoom('second')
  zeno.tab.hide('second')
  zeno.tab.close('second')
end)
zeno.on('intent.ended', function(ev)
  if ev.intent == 'tab.new' then print(ev.pane, ev.tab) end
end)
zeno.action('make', {title = 'Make a tab'}, function()
  local made = zeno.tab.new{window = 'window-2', operation = 'make', await = true}
  return made.tab .. ' ' .. made.pane
end)
",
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
            "tab.hide",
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
        11,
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
    use zeno_lua::runtime::{Outcome, Ran};
    use zeno_lua::workspace::Change;

    let mut bench = Bench::running(
        r"
zeno.on('pane.opened', function()
  zeno.window.close('window-1')
  zeno.window.focus('window-2')
  zeno.window.set_frame('window-2', {x = -40, y = 60, w = 1200, h = 850}, {display = 'side'})
end)
zeno.on('intent.ended', function(ev)
  if ev.intent == 'window.new' then print(ev.window) end
end)
zeno.action('make', {title = 'Make a window'}, function()
  local made = zeno.window.new{tab = 'second', operation = 'make', await = true}
  return made.window
end)
",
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

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "builds fixture workspace and checks all float read fields"
)]
fn float_reads_expose_window_and_tab_floats_and_focused_window_float() {
    use zeno_lua::runtime::{Outcome, Ran};
    use zeno_lua::testing::FixturePane as Pane;
    use zeno_lua::workspace::{
        Axis, FloatScope, Layout, PaneFloat, Rect, Tab, Window, WindowFloat, Workspace,
    };

    let mut bench = Bench::running(
        r"
zeno.action('inspect', {title = 'Inspect floats'}, function()
  local win = zeno.window.focused()
  local wf = zeno.pane('win-front')
  local tf = zeno.pane('tab-float')
  local tiled = zeno.pane('tiled')
  local focused = zeno.pane.focused()
  return {
    json = {
      win_count = #win.floating,
      win_back = win.floating[1],
      win_front = win.floating[2],
      wf = wf.floating,
      tf = tf.floating,
      tiled_is_nil = tiled.floating == nil,
      focused_pane = focused and focused.pane or nil,
      focused_scope = focused and focused.floating and focused.floating.scope or nil,
      layout = zeno.tab.active().layout,
    }
  }
end)
",
    );
    let back_rect =
        Rect { x_fraction: 0.1, y_fraction: 0.1, width_fraction: 0.4, height_fraction: 0.4 };
    let front_rect =
        Rect { x_fraction: 0.2, y_fraction: 0.25, width_fraction: 0.6, height_fraction: 0.5 };
    let tab_rect =
        Rect { x_fraction: 0.05, y_fraction: 0.1, width_fraction: 0.5, height_fraction: 0.6 };

    let wf_back = bench.pane_like(Pane {
        id: "id-win-back".into(),
        callsign: "win-back".into(),
        hidden: true,
        floating: Some(PaneFloat {
            scope: FloatScope::Window,
            window: Some("window-1".into()),
            tab: None,
            rect: Some(back_rect),
            minimized: Some(true),
            order: Some(0),
        }),
        ..Pane::default()
    });
    let wf_front = bench.pane_like(Pane {
        id: "id-win-front".into(),
        callsign: "win-front".into(),
        hidden: true,
        floating: Some(PaneFloat {
            scope: FloatScope::Window,
            window: Some("window-1".into()),
            tab: None,
            rect: Some(front_rect),
            minimized: Some(false),
            order: Some(1),
        }),
        ..Pane::default()
    });
    let _tf = bench.pane_like(Pane {
        id: "id-tab-float".into(),
        callsign: "tab-float".into(),
        floating: Some(PaneFloat {
            scope: FloatScope::Tab,
            window: Some("window-1".into()),
            tab: Some("t1".into()),
            rect: Some(tab_rect),
            minimized: Some(true),
            order: Some(0),
        }),
        ..Pane::default()
    });
    let _tiled = bench.pane_like(Pane {
        id: "id-tiled".into(),
        callsign: "tiled".into(),
        ..Pane::default()
    });

    bench.host.recorded().world.workspace = Workspace {
        windows: vec![Window {
            id: "window-1".into(),
            title: None,
            open: true,
            active_tab: Some("t1".into()),
            frame: None,
            display: None,
            full_screen: false,
            sidebar: true,
            sidebar_width_points: Some(220.0),
            floating: vec![
                WindowFloat {
                    pane: wf_back.id,
                    daemon: "far".into(),
                    rect: back_rect,
                    minimized: true,
                    order: 0,
                },
                WindowFloat {
                    pane: wf_front.id.clone(),
                    daemon: "local".into(),
                    rect: front_rect,
                    minimized: false,
                    order: 1,
                },
            ],
            tabs: vec![Tab {
                id: "t1".into(),
                window: "window-1".into(),
                name: None,
                color: None,
                zoomed: Vec::new(),
                layout: Some(Layout::Split {
                    axis: Axis::Columns,
                    ratio: 0.6,
                    first: Box::new(Layout::Pane {
                        pane: "id-tiled".into(),
                        daemon: "local".into(),
                    }),
                    second: Box::new(Layout::Pane { pane: "id-far".into(), daemon: "far".into() }),
                }),
            }],
        }],
        focused_window: Some("window-1".into()),
        focused_pane: Some(wf_front.id),
        displays: Vec::new(),
        ..Workspace::default()
    };

    let result = bench
        .runtime
        .start_action("subject.inspect", &Call { json: true, ..Call::from(Caller::Cli) });
    let Ran::Done(Outcome { json: Some(seen), .. }) = result else {
        panic!("inspect action did not finish with json: {result:?}");
    };
    assert_eq!(seen["win_count"], 2);
    assert_eq!(
        seen["win_back"],
        serde_json::json!({
            "pane": "id-win-back",
            "daemon": "far",
            "rect": { "x": 0.1, "y": 0.1, "w": 0.4, "h": 0.4 },
            "minimized": true,
            "order": 0
        })
    );
    assert_eq!(
        seen["win_front"],
        serde_json::json!({
            "pane": "id-win-front",
            "daemon": "local",
            "rect": { "x": 0.2, "y": 0.25, "w": 0.6, "h": 0.5 },
            "minimized": false,
            "order": 1
        })
    );
    assert_eq!(
        seen["wf"],
        serde_json::json!({
            "scope": "window",
            "window": "window-1",
            "rect": { "x": 0.2, "y": 0.25, "w": 0.6, "h": 0.5 },
            "minimized": false,
            "order": 1
        })
    );
    assert_eq!(
        seen["tf"],
        serde_json::json!({
            "scope": "tab",
            "window": "window-1",
            "tab": "t1",
            "rect": { "x": 0.05, "y": 0.1, "w": 0.5, "h": 0.6 },
            "minimized": true,
            "order": 0
        })
    );
    assert_eq!(
        seen["layout"],
        serde_json::json!({
            "axis": "columns",
            "ratio": 0.6,
            "first": { "pane": "id-tiled", "daemon": "local" },
            "second": { "pane": "id-far", "daemon": "far" },
        })
    );
    assert_eq!(seen["tiled_is_nil"], true);
    assert_eq!(seen["focused_pane"], "id-win-front");
    assert_eq!(seen["focused_scope"], "window");
}

#[test]
#[expect(clippy::too_many_lines, reason = "checks all five typed float/placement intents together")]
fn float_verbs_and_placed_pane_new_submit_typed_intents() {
    use std::collections::BTreeMap;

    use zeno_lua::host::NewPlacement;
    use zeno_lua::workspace::{Change, Rect};

    let mut bench = Bench::running(
        r"
zeno.on('pane.opened', function(ev)
  zeno.pane.move(ev.pane, {
    floating = true,
    scope = 'window',
    window = 'window-1',
    rect = { x = 0.1, y = 0.2, w = 0.6, h = 0.5 },
    minimized = true,
  })
  zeno.pane.move(ev.pane, { floating = false, tab = 't2', split = 'right' })
  zeno.pane.set_rect(ev.pane, { x = 0.25, y = 0.25, w = 0.5, h = 0.5 })
  zeno.pane.new{
    operation = 'scratch',
    name = 'scratch',
    quiet = true,
    floating = true,
    scope = 'window',
    window = 'window-1',
    rect = { x = 0.15, y = 0.15, w = 0.7, h = 0.6 },
    minimized = false,
  }
  zeno.pane.new{
    operation = 'tiled',
    tab = 't2',
    split = 'down',
  }
end)
",
    );
    bench.pane("otter");
    assert_eq!(errors(&bench), Vec::<String>::new());
    let intents = asked(&bench);
    assert_eq!(intents.len(), 5, "{intents:?}");
    assert_eq!(
        intents[0],
        Intent::Workspace {
            change: Change::PaneMove {
                pane: "id-otter".into(),
                tab: None,
                window: Some("window-1".into()),
                split: None,
                floating: Some(true),
                scope: Some("window".into()),
                rect: Some(Rect {
                    x_fraction: 0.1,
                    y_fraction: 0.2,
                    width_fraction: 0.6,
                    height_fraction: 0.5,
                }),
                minimized: Some(true),
                onto: None,
                new_tab: false,
                name: None,
            },
            guards: Guards::default(),
        }
    );
    assert_eq!(
        intents[1],
        Intent::Workspace {
            change: Change::PaneMove {
                pane: "id-otter".into(),
                tab: Some("t2".into()),
                window: None,
                split: Some("right".into()),
                floating: Some(false),
                scope: None,
                rect: None,
                minimized: None,
                onto: None,
                new_tab: false,
                name: None,
            },
            guards: Guards::default(),
        }
    );
    assert_eq!(
        intents[2],
        Intent::Workspace {
            change: Change::PaneSetRect {
                pane: "id-otter".into(),
                rect: Rect {
                    x_fraction: 0.25,
                    y_fraction: 0.25,
                    width_fraction: 0.5,
                    height_fraction: 0.5,
                },
            },
            guards: Guards::default(),
        }
    );
    assert_eq!(
        intents[3],
        Intent::New {
            pane: None,
            typed: NewPaneType::default(),
            show_in_sidebar: None,
            machine: None,
            run: None,
            directory: None,
            env: BTreeMap::default(),
            name: Some("scratch".into()),
            helper_of: None,
            hidden: false,
            quiet: Some(true),
            placement: Some(NewPlacement {
                tab: None,
                window: Some("window-1".into()),
                split: None,
                floating: Some(true),
                scope: Some("window".into()),
                rect: Some(Rect {
                    x_fraction: 0.15,
                    y_fraction: 0.15,
                    width_fraction: 0.7,
                    height_fraction: 0.6,
                }),
                minimized: Some(false),
                beside: None,
                ratio_percent: None,
            }),
            guards: Guards::default(),
        }
    );
    assert_eq!(
        intents[4],
        Intent::New {
            pane: None,
            typed: NewPaneType::default(),
            show_in_sidebar: None,
            machine: None,
            run: None,
            directory: None,
            env: BTreeMap::default(),
            name: None,
            helper_of: None,
            hidden: false,
            quiet: None,
            placement: Some(NewPlacement {
                tab: Some("t2".into()),
                window: None,
                split: Some("down".into()),
                floating: None,
                scope: None,
                rect: None,
                minimized: None,
                beside: None,
                ratio_percent: None,
            }),
            guards: Guards::default(),
        }
    );
}

#[test]
fn resizes_placed_moves_and_splits_beside_a_pane_submit_typed_intents() {
    use zeno_lua::host::NewPlacement;
    use zeno_lua::workspace::Change;

    let mut bench = Bench::running(
        r"
zeno.on('pane.opened', function(ev)
  if ev.pane ~= 'id-birch' then return end
  zeno.pane.resize('otter', { direction = 'right', by = 0.1 })
  zeno.pane.resize('otter', { equalize = true })
  zeno.pane.resize('otter', { equalize = 'row' })
  zeno.pane.move('otter', { onto = zeno.pane('birch'), split = 'up' })
  zeno.pane.move('otter', { onto = 'birch' })
  zeno.pane.move('otter', { new_tab = true, name = 'notes' })
  zeno.pane.new{ operation = 'beside', beside = 'birch', split = 'right', ratio = 0.7 }
  zeno.workspace.batch({
    { 'pane.resize', 'otter', direction = 'left' },
    { 'pane.resize', 'birch', equalize = 'column' },
  })
end)
",
    );
    bench.pane("otter");
    bench.pane("birch");
    assert_eq!(errors(&bench), Vec::<String>::new());
    let resize = |pane: &str, direction: Option<&str>, by_fraction, equalize: Option<&str>| {
        Change::PaneResize {
            pane: pane.into(),
            direction: direction.map(str::to_string),
            by_fraction,
            equalize: equalize.map(str::to_string),
        }
    };
    let moved =
        |split: Option<&str>, onto: Option<&str>, new_tab, name: Option<&str>| Change::PaneMove {
            pane: "id-otter".into(),
            tab: None,
            window: None,
            split: split.map(str::to_string),
            floating: None,
            scope: None,
            rect: None,
            minimized: None,
            onto: onto.map(str::to_string),
            new_tab,
            name: name.map(str::to_string),
        };
    let changes: Vec<_> = asked(&bench)
        .into_iter()
        .filter_map(|intent| match intent {
            Intent::Workspace { change, .. } => Some(change),
            _ => None,
        })
        .collect();
    assert_eq!(
        changes,
        [
            resize("id-otter", Some("right"), Some(0.1), None),
            resize("id-otter", None, None, Some("tab")),
            resize("id-otter", None, None, Some("row")),
            moved(Some("up"), Some("id-birch"), false, None),
            moved(None, Some("id-birch"), false, None),
            moved(None, None, true, Some("notes")),
            Change::Batch {
                changes: vec![
                    resize("id-otter", Some("left"), None, None),
                    resize("id-birch", None, None, Some("column")),
                ],
            },
        ]
    );
    let placed = asked(&bench).into_iter().find_map(|intent| match intent {
        Intent::New { placement, .. } => placement,
        _ => None,
    });
    assert_eq!(
        placed,
        Some(NewPlacement {
            split: Some("right".into()),
            beside: Some("id-birch".into()),
            ratio_percent: Some(70),
            ..NewPlacement::default()
        })
    );
}

#[test]
fn malformed_resizes_and_placements_raise_without_submitting_an_intent() {
    let mut bench = Bench::running(
        "local function raised(f, ...) local ok, problem = pcall(f, ...) return tostring(problem) end
         zeno.action('wrong', { title = 'Wrong' }, function()
           return table.concat({
             raised(zeno.pane.resize, 'otter', {}),
             raised(zeno.pane.resize, 'otter', { direction = 'north' }),
             raised(zeno.pane.resize, 'otter', { direction = 'left', equalize = true }),
             raised(zeno.pane.resize, 'otter', { direction = 'left', by = 1 }),
             raised(zeno.pane.resize, 'otter', { equalize = 'diagonal' }),
             raised(zeno.pane.resize, 'otter', { equalize = 'row', by = 0.2 }),
             raised(zeno.pane.new, { beside = 'otter' }),
             raised(zeno.pane.new, { ratio = 0.5 }),
             raised(zeno.pane.new, { split = 'right', ratio = 1.5 }),
             raised(zeno.workspace.batch, { { 'pane.move', 'otter', new_tab = true } }),
             raised(zeno.workspace.batch, { { 'pane.move', 'otter', split = 'right', onto = {} } }),
           }, '\\n')
         end)",
    );
    bench.pane("otter");
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(lines.len(), 11, "{outcome:?}");
    for (line, expected) in lines.iter().zip([
        "`direction` or `equalize` is required",
        "`direction` must be",
        "give `direction` or `equalize`, not both",
        "`by` must be a number between 0 and 1",
        "`equalize` must be true",
        "`equalize` takes none",
        "say which side with `split`",
        "say which side with `split`",
        "`ratio` must be a number between 0 and 1",
        "stays a call of its own",
        "change 1 `onto`: expected a pane",
    ]) {
        assert!(line.contains(expected), "{line} lacks {expected}");
    }
    assert!(asked(&bench).is_empty());
}

#[test]
fn malformed_float_options_raise_without_submitting_an_intent() {
    let mut bench = Bench::running(
        "local function raised(f, ...) local ok, problem = pcall(f, ...) return tostring(problem) end
         zeno.action('wrong', { title = 'Wrong' }, function()
           return table.concat({
             raised(zeno.pane.set_rect, 'otter', 'not-a-table'),
             raised(zeno.pane.set_rect, 'otter', { x = 0.1, y = 0.2, w = 0.5 }),
             raised(zeno.pane.set_rect, 'otter', { x = 0.1, y = 0.2, w = 0.5, h = 'tall' }),
             raised(zeno.pane.set_rect, 'otter', { x = 0.1, y = 0.2, w = 0.5, h = 0.5, z = 1 }),
             raised(zeno.pane.move, 'otter', { floating = 'yes' }),
             raised(zeno.pane.move, 'otter', { rect = { x = 0.1, y = 0.1 } }),
             raised(zeno.pane.new, { operation = 'bad', minimized = 'no' }),
             raised(zeno.pane.new, { operation = 'bad', scope = 42 }),
           }, '\\n')
         end)",
    );
    bench.pane("otter");
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let said: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(said.len(), 8, "{outcome:?}");
    assert!(said[0].contains("invalid rect"), "{said:?}");
    assert!(said[1].contains("`h`"), "{said:?}");
    assert!(said[2].contains("expected f64"), "{said:?}");
    assert!(said[3].contains("`z`"), "{said:?}");
    assert!(said[4].contains("`floating`"), "{said:?}");
    assert!(said[5].contains("`w`"), "{said:?}");
    assert!(said[6].contains("`minimized`"), "{said:?}");
    assert!(said[7].contains("`scope`"), "{said:?}");
    assert!(asked(&bench).is_empty());
}

#[test]
fn a_window_reads_its_sidebar_and_sets_it_with_its_own_verb() {
    use zeno_lua::workspace::{Change, Window, Workspace};

    let mut bench = Bench::running(
        "zeno.action('flip', { title = 'Flip' }, function()
           local window = zeno.window.focused()
           zeno.window.set_sidebar(window.id, not window.sidebar, { width_points = 300 })
           return tostring(window.sidebar) .. ' ' .. tostring(window.sidebar_width_points)
         end)",
    );
    bench.host.recorded().world.workspace = Workspace {
        windows: vec![Window {
            id: "window-1".into(),
            title: None,
            open: true,
            active_tab: None,
            frame: None,
            display: None,
            full_screen: false,
            sidebar: true,
            sidebar_width_points: Some(260.0),
            floating: Vec::new(),
            tabs: Vec::new(),
        }],
        focused_window: Some("window-1".into()),
        ..Workspace::default()
    };
    let outcome = bench.runtime.run_action("subject.flip", &Call::from(Caller::Cli));
    assert_eq!(outcome.stdout.trim(), "true 260.0", "{outcome:?}");
    let intents = asked(&bench);
    assert!(
        matches!(intents.as_slice(), [Intent::Workspace { change: Change::WindowSetSidebar {
            window, shown: false, width_points: Some(width) }, .. }]
            if window == "window-1" && width.to_bits() == 300.0_f64.to_bits()),
        "{intents:?}"
    );
}

#[test]
fn a_batch_is_one_intent_holding_its_changes_in_order() {
    use zeno_lua::workspace::Change;

    let mut bench = Bench::running(
        "zeno.on('pane.opened', function(ev)
           zeno.workspace.batch({
             { 'tab.zoom', 'second', panes = { ev.pane } },
             { 'window.set_frame', 'window-2', frame = { x = 0, y = 25, w = 1600, h = 900 } },
             { 'window.set_sidebar', 'window-2', shown = false },
             { 'pane.focus', 'otter' },
             { 'tab.reorder', 'second', placement = { index = 1 } },
           }, { operation = 'pop' })
         end)",
    );
    bench.pane("otter");
    assert_eq!(errors(&bench), Vec::<String>::new());
    let intents = asked(&bench);
    let [Intent::Workspace { change: Change::Batch { changes }, .. }] = intents.as_slice() else {
        panic!("not one batch: {intents:?}");
    };
    let words: Vec<_> = changes.iter().map(|change| change.verb().as_str()).collect();
    assert_eq!(
        words,
        ["tab.zoom", "window.set_frame", "window.set_sidebar", "pane.focus", "tab.reorder"]
    );
    assert!(matches!(&changes[0], Change::TabZoom { tab, panes }
        if tab == "second" && panes == &["id-otter".to_string()]));
    assert!(matches!(
        &changes[2],
        Change::WindowSetSidebar { shown: false, width_points: None, .. }
    ));
    assert!(matches!(&changes[3], Change::PaneFocus { pane } if pane == "id-otter"));
    assert!(matches!(&changes[4], Change::TabReorder { index: Some(1), .. }));
    assert_eq!(intents[0].name(), "workspace.batch");
}

#[test]
fn a_malformed_batch_raises_without_submitting_anything() {
    let mut bench = Bench::running(
        "local function raised(...) local ok, problem = pcall(zeno.workspace.batch, ...) return tostring(problem) end
         zeno.action('wrong', { title = 'Wrong' }, function()
           return table.concat({
             raised({}),
             raised({ { 'tab.close', 'second' } }),
             raised({ { 'tab.focus', 'second' }, { 'window.set_sidebar', 'window-1', shown = false, colour = 'x' } }),
             raised({ { 'window.set_sidebar', 'window-1' } }),
             raised({ { 'tab.focus', 'second' }, 'nope' }),
             raised({ { 'window.set_sidebar', 'window-1', shown = true, width_points = -4 } }),
             raised({ { 'workspace.batch' } }),
             raised('nope'),
             raised({ { 'tab.focus', 'second' }, nil, { 'window.focus', 'window-9' } }),
           }, '\\n')
         end)",
    );
    let outcome = bench.runtime.run_action("subject.wrong", &Call::from(Caller::Cli));
    let said: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(said.len(), 9, "{outcome:?}");
    assert!(said[0].contains("at least one change"), "{said:?}");
    assert!(said[1].contains("change 1: `tab.close` cannot be batched"), "{said:?}");
    assert!(
        said[2].contains("change 2 (window.set_sidebar): `colour` is not an option"),
        "{said:?}"
    );
    assert!(said[3].contains("say true or false"), "{said:?}");
    assert!(said[4].contains("change 2 is a string, not a table"), "{said:?}");
    assert!(said[5].contains("`width_points` must be a positive number"), "{said:?}");
    assert!(said[6].contains("`workspace.batch` cannot be batched"), "{said:?}");
    assert!(said[7].contains("expected a list of changes"), "{said:?}");
    assert!(said[8].contains("no gaps"), "{said:?}");
    assert!(asked(&bench).is_empty());
}
#[test]
fn a_pane_read_past_the_plugins_memory_gives_a_reason_and_leaves_it_running() {
    let mut bench = Bench::running(
        "zeno.action('read', { title = 'Read' }, function()
           local page, why = zeno.pane.read('otter')
           local last = zeno.pane.read('otter', { rows = 1 })
           return tostring(page) .. '|' .. why .. '|' .. last.text
         end)",
    );
    let otter = bench.pane("otter");
    let rows = vec!["x".repeat(bench.runtime.limits().memory_bytes), "last".to_string()];
    let text = PaneRows { rows, ..PaneRows::default() };
    bench.host.recorded().pane_rows.insert(otter.id, text);
    let outcome = bench.runtime.run_action("subject.read", &Call::from(Caller::Cli));
    assert_eq!(outcome.stdout.trim(), "nil|cannot|last", "{outcome:?}");
}
#[test]
fn a_pane_is_sized_by_points_or_by_a_step_and_anything_else_raises() {
    use zeno_lua::workspace::{Change, FontSize};

    let mut bench = Bench::running(
        r"
zeno.action('size', {title = 'Size'}, function()
  for _, size in ipairs({3, -900, 'larger'}) do zeno.pane.set_font_size('id-otter', size) end
  for _, bad in ipairs({1.5, 'bigger', true}) do
    print(pcall(zeno.pane.set_font_size, 'id-otter', bad))
  end
  print(pcall(zeno.pane.set_font_size, 'id-otter'))
  print(zeno.pane.font_size('id-otter'), zeno.pane.font_size('nobody'))
end)",
    );
    bench.pane("otter");
    let run = |bench: &mut Bench| {
        let before = bench.printed().len();
        let went = bench.runtime.run_action("subject.size", &Call::from(Caller::Cli));
        assert_eq!(went.exit, 0, "{went:?}");
        bench.printed()[before..].join("\n")
    };
    let without_a_workspace = run(&mut bench);
    assert!(without_a_workspace.ends_with("nil\tnil"), "{without_a_workspace}");
    let refusals = without_a_workspace.matches("a whole number of points").count();
    assert_eq!(refusals, 4, "{without_a_workspace}");
    let sizes: Vec<_> = asked(&bench)
        .into_iter()
        .map(|intent| match intent {
            Intent::Workspace { change: Change::PaneSetFontSize { pane, size }, .. } => {
                assert_eq!(pane, "id-otter");
                size
            }
            other => panic!("not a size: {other:?}"),
        })
        .collect();
    let points = FontSize::OffsetPoints;
    assert_eq!(sizes, [points(3), points(-64), FontSize::Step("larger".into())]);

    bench.host.recorded().world.workspace.font_size_offsets = Some(BTreeMap::new());
    assert!(run(&mut bench).ends_with("0\tnil"));
}

#[test]
fn a_page_of_history_past_the_plugins_memory_gives_a_reason_and_leaves_it_running() {
    let mut bench = Bench::running(
        "zeno.action('read', { title = 'Read' }, function()
           local page, why = zeno.msg.history('plan')
           local last = zeno.msg.history({ group = 'plan' }, { limit = 1 })
           return tostring(page) .. '|' .. why .. '|' .. last.entries[1].post.body
         end)",
    );
    let plan = FixtureGroup { group: "plan".into(), owned: true, ..FixtureGroup::default() };
    bench.host.recorded().world.groups.push(plan);
    let post = |number, body: String| zeno_api::Entry {
        number,
        what: Some(zeno_api::entry::What::Post(zeno_api::Post { body, ..Default::default() })),
        ..Default::default()
    };
    let large = "x".repeat(bench.runtime.limits().memory_bytes);
    let entries = vec![post(1, large), post(2, "last".to_string())];
    let log = GroupLog { entries, ..GroupLog::default() };
    bench.host.recorded().group_logs.insert("plan".to_string(), log);
    let outcome = bench.runtime.run_action("subject.read", &Call::from(Caller::Cli));
    assert_eq!(outcome.stdout.trim(), "nil|cannot|last", "{outcome:?}");
}
