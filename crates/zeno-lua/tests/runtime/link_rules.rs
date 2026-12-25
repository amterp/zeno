use std::time::Duration;

use zeno_core::composition::DaemonId;
use zeno_core::intent::PluginLinkClick;
use zeno_core::link_rules::Target;
use zeno_core::mirror::backend::PaneId;
use zeno_core::overlay::PreviewLoad;
use zeno_lua::check::check;
use zeno_lua::host::ExecResult;
use zeno_lua::loader::{Layer, PluginSource};
use zeno_lua::runtime::{Call, Caller, LoadOutcome, Ran};

use crate::bench::Bench;
use crate::harness::run;

const RULE: &str = r#"zeno.link_rule {
    id = "ticket_1", pattern = "REF-([0-9]+)", priority = -3, action = "show",
    preview = "Open issue $1",
}"#;
const ACTION: &str = r#"zeno.action("show", { title = "Show" }, function() end)"#;

fn tracker(init: &str) -> PluginSource {
    PluginSource::in_memory(
        "name = 'tracker'\nversion = '1.0.0'\napi = '0.5'\n",
        &[("init.lua", init)],
        Layer::Local,
    )
    .unwrap()
}

#[test]
fn a_link_rule_resolves_a_registered_action_after_init() {
    let mut bench = Bench::new();
    let source = tracker(&format!("{RULE}\n{ACTION}"));
    assert!(check(&source).ok());
    bench.load(&[source]);
    let rule = bench.runtime.link_rules().next().unwrap();
    assert_eq!(rule.rule.target, Target::Action("tracker.show".to_string()));
    assert_eq!(rule.priority, -3);
    assert_eq!(
        rule.rule.preview_template().unwrap().expand_preview(b"REF-12", &[Some(b"12")]).as_deref(),
        Some("Open issue 12"),
    );
    bench.load(&[]);
    assert!(bench.runtime.link_rules().next().is_none());
}

#[test]
fn plugin_check_and_runtime_refuse_invalid_link_rules() {
    let mut bench = Bench::new();
    for (code, message) in [
        (RULE.to_string(), "did not register"),
        (format!("{RULE}\n{ACTION}\n{RULE}"), "registered twice"),
        (RULE.replace("ticket_1", "Ticket"), "[a-z0-9_-]+"),
        (RULE.replace("action = \"show\"", "action = function() end"), "action must be a string"),
        (RULE.replace("action = \"show\"", "url = \"https://$1/issue\""), "literal host"),
        (
            RULE.replace("action = \"show\"", "url = \"https://docs.example/\", action = \"show\""),
            "exactly one",
        ),
    ] {
        let source = tracker(&code);
        let report = check(&source);
        assert!(!report.ok(), "{code}");
        assert!(report.errors.iter().any(|error| error.contains(message)), "{report:?}");
        assert!(matches!(bench.load(&[source])[0].outcome, LoadOutcome::Failed { .. }));
        let (_, detail) = bench.runtime.link_rule_failures().next().unwrap();
        assert!(detail.unwrap().contains(message));
    }
}

#[test]
fn a_remote_daemon_refuses_rules_at_load() {
    let mut bench = Bench::new();
    let source = tracker(&format!("{RULE}\n{ACTION}"));
    bench.load(std::slice::from_ref(&source));
    assert!(bench.runtime.link_rules().next().is_some());
    bench.runtime.set_workstation(false);
    assert!(matches!(bench.load(&[source])[0].outcome, LoadOutcome::Failed { .. }));
    assert!(bench.runtime.link_rules().next().is_none());
    let (_, detail) = bench.runtime.link_rule_failures().next().unwrap();
    assert!(detail.unwrap().contains("workstation daemon"));
}

const LOADS: &str = r#"
zeno.link_rule {
  id = "issue", pattern = "REF-([0-9]+)", url = "https://tracker.example/$1",
  preview = {
    cache_ms = 5000, pin = true,
    load = function(ctx)
      assert(ctx.caller == "hover" and ctx.interactive == false)
      if ctx.args.captures[1] == "0" then return nil end
      if ctx.args.captures[1] == "1" then return { title = "x", composer = {} } end
      if ctx.args.captures[1] == "2" then error("secret " .. ctx.args.match) end
      if ctx.args.captures[1] == "4" then return { title = "x", tone = ctx.args.match } end
      if ctx.args.captures[1] == "3" then ui.pick { title = "Which?", options = { "a" } } end
      local ran = zeno.exec({ "tracker", "show", ctx.args.captures[1] })
      return { title = ran.stdout, status = "Open" }
    end,
  },
}
zeno.link_rule { id = "short", pattern = "SHORT", url = "https://tracker.example/",
  preview = function(ctx) return { title = ctx.args.match } end }
zeno.link_rule { id = "static", pattern = "STATIC", url = "https://tracker.example/",
  preview = "Static" }
"#;

fn hover(text: &str, capture: &str) -> Call {
    Call {
        link: Some(PluginLinkClick {
            pane: PaneId::new("p1"),
            daemon: DaemonId::new("local"),
            text: text.into(),
            captures: vec![Some(capture.into())],
        }),
        ..Call::from(Caller::Hover)
    }
}

#[test]
fn a_preview_function_declares_what_shows_while_it_loads() {
    let mut bench = Bench::new();
    let source = tracker(LOADS);
    assert!(check(&source).ok(), "{:?}", check(&source));
    bench.load(&[source]);
    let rules: Vec<_> = bench.runtime.link_rules().collect();
    let preview = |id: &str| rules.iter().find(|rule| rule.id == id).unwrap().rule.overlay.clone();
    let issue = preview("issue").unwrap();
    assert!(issue.pin);
    assert_eq!(issue.load, Some(PreviewLoad { cache_ms: 5000 }));
    assert_eq!(issue.overlay.card.unwrap().title.as_deref(), Some("$0"));
    let short = preview("short").unwrap();
    assert_eq!(short.load, Some(PreviewLoad { cache_ms: PreviewLoad::DEFAULT_CACHE_MS }));
    assert_eq!(preview("static"), None);
}

#[test]
fn a_preview_function_returns_a_card_nothing_or_a_failure() {
    let mut bench = Bench::new();
    bench.load(&[tracker(LOADS)]);
    let mut load = |rule: &str, text: &str, capture: &str| match bench.runtime.start_link_preview(
        "tracker",
        rule,
        &hover(text, capture),
    ) {
        Ran::Done(outcome) => outcome,
        other => panic!("{other:?}"),
    };
    let shown = load("short", "SHORT", "");
    assert_eq!((shown.exit, shown.json), (0, Some(serde_json::json!({ "title": "SHORT" }))));
    let nothing = load("issue", "REF-0", "0");
    assert_eq!((nothing.exit, nothing.json), (0, None));
    assert!(load("issue", "REF-1", "1").stderr.contains("no actions, choices or composer"));
    let failed = load("issue", "REF-2", "2");
    assert_eq!((failed.exit, failed.stderr.as_str()), (1, "The link preview failed."));
    assert_eq!(load("issue", "REF-3", "3").exit, 1, "a hover is never asked anything");
    assert_eq!(load("static", "STATIC", "").exit, 2);
}

/// Every plugin of the daemon would wait with it, for longer than a preview may take.
#[test]
fn a_preview_cannot_wait_for_a_window() {
    let mut bench = Bench::new();
    bench.load(&[tracker(
        "zeno.link_rule { id = 'shot', pattern = 'SHOT', url = 'https://tracker.example/',
           preview = function()
             local _, window = pcall(zeno.window.screenshot, 'window-1')
             local _, canvas = pcall(zeno.canvas.screenshot, 'p1')
             local _, scroll = pcall(zeno.canvas.scroll, 'p1', { to = 'top' })
             return {
               title = tostring(window), status = tostring(canvas),
               body = { markdown = tostring(scroll) },
             }
           end }",
    )]);
    let ran = bench.runtime.start_link_preview("tracker", "shot", &hover("SHOT", ""));
    let Ran::Done(outcome) = ran else { panic!("{ran:?}") };
    let card = outcome.json.expect("a card");
    for (said, verb) in [
        (&card["title"], "zeno.window.screenshot"),
        (&card["status"], "zeno.canvas.screenshot"),
        (&card["body"]["markdown"], "zeno.canvas.scroll"),
    ] {
        let said = said.as_str().unwrap();
        assert!(said.contains(verb) && said.contains("link preview"), "{said}");
    }
}

#[test]
fn a_preview_waits_on_exec_and_giving_it_up_cancels_the_program() {
    let mut bench = Bench::new();
    bench.load(&[tracker(LOADS)]);
    let result =
        ExecResult { exit_code: Some(0), stdout: b"Broken".to_vec(), ..ExecResult::default() };
    let start = |bench: &mut Bench| match bench.runtime.start_link_preview(
        "tracker",
        "issue",
        &hover("REF-7", "7"),
    ) {
        Ran::Waits(run) => run,
        other => panic!("{other:?}"),
    };
    bench.host.expect_exec(Duration::from_secs(1), result.clone());
    let run = start(&mut bench);
    let (id, exec) = bench.host.exec_requests().pop().unwrap();
    assert_eq!(exec.argv, ["tracker", "show", "7"]);
    bench.runtime.exec_finished(id, &result);
    let finished = bench.runtime.take_finished();
    let [(done, Ran::Done(outcome))] = finished.as_slice() else { panic!("{finished:?}") };
    assert_eq!(*done, run);
    assert_eq!(outcome.json, Some(serde_json::json!({ "title": "Broken", "status": "Open" })));

    bench.host.expect_exec(Duration::from_secs(1), result.clone());
    let run = start(&mut bench);
    let (id, _) = bench.host.exec_requests().pop().unwrap();
    bench.runtime.give_up(run, "too slow");
    bench.runtime.exec_finished(id, &result);
    assert!(bench.runtime.take_finished().is_empty());
}

#[test]
fn a_refused_card_is_a_failure_that_quotes_nothing_from_the_terminal() {
    let mut bench = Bench::new();
    bench.load(&[tracker(LOADS)]);
    let mut load =
        || match bench.runtime.start_link_preview("tracker", "issue", &hover("hunter2", "4")) {
            Ran::Done(outcome) => outcome.stderr,
            other => panic!("{other:?}"),
        };
    for _ in 0..5 {
        let refused = load();
        assert!(refused.contains("cannot show"), "{refused}");
        assert!(!refused.contains("hunter2"), "{refused}");
    }
    assert!(load().contains("kept failing"), "five refused cards turn the preview off");
}

#[test]
fn a_preview_that_always_runs_out_of_time_is_turned_off() {
    let mut bench = Bench::new();
    bench.load(&[tracker(LOADS)]);
    for _ in 0..5 {
        bench.host.expect_exec(Duration::from_secs(1), ExecResult::default());
        let started = bench.runtime.start_link_preview("tracker", "issue", &hover("REF-7", "7"));
        let Ran::Waits(run) = started else { panic!("{started:?}") };
        bench.runtime.give_up(run, "too slow");
    }
    let off = bench.runtime.start_link_preview("tracker", "issue", &hover("REF-7", "7"));
    let Ran::Done(off) = off else { panic!("{off:?}") };
    assert!(off.stderr.contains("kept failing"), "{}", off.stderr);
}

#[test]
fn a_preview_table_refuses_what_it_cannot_load() {
    for (preview, message) in [
        ("{ load = 'x' }", "preview.load must be a function"),
        ("{ load = function() end, cache_ms = -1 }", "preview.cache_ms is 0 to"),
        ("{ load = function() end, cache_ms = 3600001 }", "preview.cache_ms is 0 to"),
        ("{ cache_ms = 5 }", "needs preview.load"),
        ("{ load = function() end, delay = 5 }", "invalid overlay preview"),
    ] {
        let report = check(&tracker(&format!(
            "zeno.link_rule {{ id = 'a', pattern = 'A', url = 'https://a.example/', \
             preview = {preview} }}"
        )));
        assert!(report.errors.iter().any(|error| error.contains(message)), "{preview}: {report:?}");
    }
}

#[test]
fn the_test_library_loads_a_preview() {
    let report = run(
        "0.11",
        LOADS,
        r#"
        t.case("loads", function()
          t.exec_fixture { stdout = "Broken", at = "1s" }
          local ran = t.link_preview("issue", { match = "REF-7", captures = { "7" } })
          assert(ran.waits)
          t.advance("1s")
          assert(t.resumed().json.title == "Broken")
        end)
        "#,
    );
    assert!(report.passed(), "{}", report.render());
}
