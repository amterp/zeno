use std::time::Duration;

use serde_json::json;
use zeno_lua::host::{ExecResult, JsonMap, PluginId, PluginSettings};
use zeno_lua::loader::PluginSource;
use zeno_lua::prompt::MOST_WAITING;
use zeno_lua::runtime::{Call, Caller, Outcome, Ran};
use zeno_lua::testing::{FixturePane, Harness};

use crate::bench::{Bench, plugin};

const CALLS: &str = r"
local function exec()
  local result = zeno.exec({'example', 'a b'}, { stdin = 'abc\0', timeout_ms = 500 })
  return {json = {
    ok = result.ok, timed_out = result.timed_out, code = result.exit_code,
    bytes = result.stdout and #result.stdout, last = result.stdout and result.stdout:byte(-1),
    clipped = result.stdout_truncated, reason = result.reason,
  }}
end
zeno.action('exec', {title = 'Exec'}, exec)
zeno.command('exec-fixture', {summary = 'Run a fixture', run = exec})
zeno.action('prompt', {title = 'Ask', interactive = true}, function()
  return ui.input{title = 'Say something'}
end)
zeno.on('pane.facts', function()
  local ok, error = pcall(zeno.exec, {'should not start'})
  assert(not ok and error:find('on_exit', 1, true))
  print('listener expected on_exit')
end)
zeno.on('daemon.started', function()
  zeno.after('10ms', function()
    local ok, error = pcall(zeno.exec, {'should not start'})
    assert(not ok and error:find('on_exit', 1, true))
    print('timer expected on_exit')
  end)
end)
";

fn done(ran: Ran) -> Outcome {
    match ran {
        Ran::Done(outcome) => outcome,
        other => panic!("the handler did not finish: {other:?}"),
    }
}

fn watch_fixture() -> (Harness, FixturePane) {
    use zeno_lua::loader::{Layer, PluginSource};

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/watch");
    let source = PluginSource::from_dir(&path, Layer::Builtin).unwrap();
    let mut harness = Harness::new(&source).unwrap();
    let pane = harness.pane(&JsonMap::new()).unwrap();
    (harness, pane)
}

#[test]
fn watch_polling_waits_for_each_check_and_fires_on_a_matching_nonzero_exit() {
    use serde_json::{Value, json};

    let (mut harness, pane) = watch_fixture();
    harness.expect_exec(Duration::ZERO, ExecResult { exit_code: Some(127), ..Default::default() });
    harness.expect_exec(
        Duration::from_secs(3),
        ExecResult { exit_code: Some(4), stdout: b"ready\n".to_vec(), ..Default::default() },
    );
    let argv = ["watch", "add", "--every", "2s", "--cmd", "check", "--match", "^ready$"]
        .map(str::to_string);
    let ran = harness.run_command(&argv, Some(&pane.id), Some("/checkout".into())).unwrap();
    assert!(matches!(ran, Ran::Waits(_)));
    let added = done(harness.resumed().unwrap());
    assert_eq!(added.exit, 0, "{added:?}");
    assert!(harness.intents().is_empty());

    harness.advance(Duration::from_secs(4));
    let requests = harness.exec_requests();
    assert_eq!(requests.len(), 2, "a slow check must not overlap another");
    assert_eq!(requests[1].1.cwd.as_deref(), Some("/checkout"));
    assert_eq!(requests[1].1.argv, ["sh", "-c", "check"]);
    assert!(harness.intents().is_empty());

    harness.advance(Duration::from_secs(1));
    let tells = harness.intents();
    assert_eq!(tells.len(), 1);
    assert_eq!(tells[0]["to"], json!([pane.id]));
    let body = tells[0].get("body").and_then(Value::as_str).unwrap();
    assert!(body.contains("(exit 4)\nready"), "{body:?}");
    harness.advance(Duration::from_secs(10));
    assert_eq!(harness.exec_requests().len(), 2);
}

#[test]
fn watch_polling_wakes_the_owner_when_a_later_exec_cannot_start() {
    use serde_json::Value;
    use zeno_lua::host::IoFailure;

    let (mut harness, pane) = watch_fixture();
    harness.expect_exec(Duration::ZERO, ExecResult { exit_code: Some(127), ..Default::default() });
    harness.expect_exec(
        Duration::ZERO,
        ExecResult { failure: Some(IoFailure::new("not_found")), ..Default::default() },
    );
    let argv = ["watch", "add", "--every", "2s", "--cmd", "check"].map(str::to_string);
    harness.run_command(&argv, Some(&pane.id), None).unwrap();
    let added = done(harness.resumed().unwrap());
    assert_eq!(added.exit, 0, "{added:?}");
    assert!(harness.intents().is_empty());
    harness.advance(Duration::from_secs(2));
    let tells = harness.intents();
    assert_eq!(tells.len(), 1);
    let body = tells[0].get("body").and_then(Value::as_str).unwrap();
    assert!(
        body.contains("failed: could not start check (No such file or directory.)"),
        "{body:?}"
    );
    harness.advance(Duration::from_secs(10));
    assert_eq!(harness.exec_requests().len(), 2);
}

#[test]
fn watch_polling_resumes_at_the_same_deadline_after_a_handoff() {
    let (mut harness, pane) = watch_fixture();
    harness.expect_exec(Duration::ZERO, ExecResult { exit_code: Some(1), ..Default::default() });
    let argv = ["watch", "add", "--every", "10s", "--cmd", "check"].map(str::to_string);
    harness.run_command(&argv, Some(&pane.id), None).unwrap();
    assert_eq!(done(harness.resumed().unwrap()).exit, 0);
    harness.advance(Duration::from_secs(4));
    harness.handoff().unwrap();
    harness.expect_exec(Duration::ZERO, ExecResult { exit_code: Some(0), ..Default::default() });
    harness.advance(Duration::from_secs(5));
    assert_eq!(harness.exec_requests().len(), 1);
    assert!(harness.intents().is_empty());
    harness.advance(Duration::from_secs(1));
    assert_eq!(harness.exec_requests().len(), 2);
    assert_eq!(harness.intents().len(), 1);
}

#[test]
fn watch_polling_restarts_a_check_interrupted_by_a_refused_handoff() {
    let (mut harness, pane) = watch_fixture();
    harness.expect_exec(Duration::ZERO, ExecResult { exit_code: Some(1), ..Default::default() });
    let argv = ["watch", "add", "--every", "2s", "--cmd", "check"].map(str::to_string);
    harness.run_command(&argv, Some(&pane.id), None).unwrap();
    assert_eq!(done(harness.resumed().unwrap()).exit, 0);
    harness.expect_exec(
        Duration::from_secs(10),
        ExecResult { exit_code: Some(1), ..Default::default() },
    );
    harness.advance(Duration::from_secs(2));
    assert_eq!(harness.exec_requests().len(), 2);
    harness.expect_exec(Duration::ZERO, ExecResult { exit_code: Some(0), ..Default::default() });
    harness.handoff_refused().unwrap();
    assert_eq!(harness.exec_requests().len(), 3);
    assert_eq!(harness.intents().len(), 1);
}

#[test]
fn watch_polling_discards_an_add_interrupted_by_handoff() {
    for refused in [false, true] {
        let (mut harness, pane) = watch_fixture();
        harness.expect_exec(
            Duration::from_secs(10),
            ExecResult { exit_code: Some(1), ..Default::default() },
        );
        let argv = ["watch", "add", "--every", "2s", "--cmd", "check"].map(str::to_string);
        let add = harness.run_command(&argv, Some(&pane.id), None).unwrap();
        assert!(matches!(add, Ran::Waits(_)));
        if refused {
            harness.handoff_refused().unwrap();
        } else {
            harness.handoff().unwrap();
        }
        let list = ["watch", "list", "--json"].map(str::to_string);
        let shown = done(harness.run_command(&list, Some(&pane.id), None).unwrap());
        assert_eq!(shown.json.unwrap(), serde_json::json!([]), "refused = {refused}");
        assert!(harness.intents().is_empty());
    }
}

#[test]
fn exec_resumes_an_action_and_a_command_with_binary_output() {
    let mut harness = Harness::new(&plugin("subject", CALLS)).unwrap();
    let delay = Duration::from_millis(20);
    let result = ExecResult {
        exit_code: Some(3),
        stdout: vec![0, 255],
        stdout_truncated: true,
        ..ExecResult::default()
    };
    harness.expect_exec(delay, result.clone());
    harness.expect_exec(delay, result);
    assert!(matches!(
        harness.run_action("exec", JsonMap::new(), None, None).unwrap(),
        Ran::Waits(_)
    ));
    assert!(matches!(
        harness.run_command(&["exec-fixture".to_owned()], None, None).unwrap(),
        Ran::Waits(_)
    ));
    let requests = harness.exec_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].1.argv, ["example", "a b"]);
    assert_eq!(requests[0].1.stdin, b"abc\0");
    assert_eq!(requests[0].1.timeout, Duration::from_millis(500));
    assert!(harness.resumed().is_none());
    harness.advance(delay);
    for _ in 0..2 {
        let outcome = done(harness.resumed().unwrap());
        assert_eq!(
            outcome.json.unwrap(),
            serde_json::json!({"ok": false, "timed_out": false, "code": 3, "bytes": 2, "last": 255, "clipped": true})
        );
    }
    assert!(harness.resumed().is_none());
}

#[test]
fn exec_callbacks_run_once_and_listeners_and_timers_need_a_callback() {
    let mut bench = Bench::running(&format!(
        "{CALLS}\nzeno.on('pane.facts', function()
            local accepted = zeno.exec({{'valid'}}, {{on_exit = function(result)
                print('callback ' .. tostring(result.timed_out))
            end}})
            assert(accepted.ok)
        end)"
    ));
    bench.host.expect_exec(Duration::ZERO, ExecResult { timed_out: true, ..ExecResult::default() });
    let pane = bench.pane("otter");
    bench.facts(&pane, serde_json::json!({}));
    let (id, result) = bench.host.take_exec().unwrap();
    assert_eq!(bench.host.exec_requests().len(), 1);
    assert_eq!(bench.printed(), ["listener expected on_exit"]);
    bench.runtime.exec_finished(id, &result);
    bench.runtime.exec_finished(id, &result);
    assert_eq!(bench.printed(), ["listener expected on_exit", "callback true"]);

    let mut harness = Harness::new(&plugin("subject", CALLS)).unwrap();
    harness.advance(Duration::from_millis(11));
    assert!(harness.exec_requests().is_empty());
    assert!(
        harness
            .logged()
            .iter()
            .any(|log| log.fields.values().any(|value| value == "timer expected on_exit"))
    );
}

#[test]
fn exec_shares_the_wait_limit_and_lifecycle_of_actions() {
    let mut bench = Bench::running(CALLS);
    let mut waiting = Vec::new();
    for _ in 1..MOST_WAITING {
        bench.host.expect_exec(Duration::from_secs(1), ExecResult::default());
        let Ran::Waits(run) = bench.runtime.start_action("subject.exec", &Call::from(Caller::Cli))
        else {
            panic!("exec should have parked")
        };
        waiting.push(run);
    }
    assert!(matches!(
        bench.runtime.start_action(
            "subject.prompt",
            &Call { interactive: true, ..Call::from(Caller::Omni) }
        ),
        Ran::Asks(_)
    ));
    let refused = done(bench.runtime.start_action("subject.exec", &Call::from(Caller::Cli)));
    assert!(refused.stderr.contains("handlers are already waiting"), "{refused:?}");
    assert_eq!(bench.host.exec_requests().len(), MOST_WAITING - 1);
    bench.runtime.quiesce();
    for ((run, ended), expected) in bench.runtime.take_finished().into_iter().zip(waiting) {
        assert_eq!(run, expected);
        let outcome = done(ended);
        assert_eq!(outcome.exit, 75);
        assert_eq!(outcome.json.unwrap()["reason"], "handoff");
    }
}

#[test]
fn exec_rejects_invalid_input_before_submission_and_honors_admission_refusal() {
    let mut bench = Bench::running(&format!(
        "{CALLS}\nzeno.action('invalid', {{title = 'Validation'}}, function()
          for _, argv in ipairs({{{{}}, {{[1] = 'a', [3] = 'b'}}, {{'a', 1}}, {{'a\\0'}}}}) do
            assert(not pcall(zeno.exec, argv))
          end
          assert(not pcall(zeno.exec, {{'a'}}, {{timeout_ms = 300001}}))
          assert(not pcall(zeno.exec, {{'a'}}, {{max_output_bytes = 4194305}}))
          return 'checked'
        end)"
    ));
    let call = Call::from(Caller::Cli);
    assert_eq!(done(bench.runtime.start_action("subject.invalid", &call)).stdout, "checked");
    assert!(bench.host.exec_requests().is_empty());
    let refused = done(bench.runtime.start_action("subject.exec", &call));
    assert_eq!(refused.json.unwrap()["reason"], "exec_unavailable");
    assert_eq!(bench.status("subject").exec_total, 0);

    bench.host.expect_exec(Duration::ZERO, ExecResult::default());
    assert!(matches!(bench.runtime.start_action("subject.exec", &call), Ran::Waits(_)));
    bench.runtime.reload(&PluginId::new("subject").unwrap()).unwrap();
    let finished = bench.runtime.take_finished();
    assert_eq!(finished.len(), 1);
    assert_eq!(done(finished.into_iter().next().unwrap().1).json.unwrap()["reason"], "cancelled");
    assert!(bench.host.take_exec().is_none());
}

#[test]
fn exec_status_counts_admitted_jobs_and_cpu_for_each_resume() {
    let mut bench = Bench::running(CALLS);
    let call = Call::from(Caller::Cli);
    let duration_ms = 40;
    let duration = Duration::from_millis(duration_ms);
    for (index, timed_out) in [false, true].into_iter().enumerate() {
        bench.host.expect_exec(
            duration,
            ExecResult {
                exit_code: (!timed_out).then_some(0),
                timed_out,
                duration_ms,
                ..ExecResult::default()
            },
        );
        assert!(matches!(bench.runtime.start_action("subject.exec", &call), Ran::Waits(_)));
        let status = bench.status("subject");
        assert_eq!(status.exec_active, 1);
        assert_eq!(status.exec_total, index as u64 + 1);
        assert_eq!(status.invocations_total, 2 * index as u64 + 1);
        bench.clock.wait(duration);
        let (id, result) = bench.host.take_exec().unwrap();
        bench.runtime.exec_finished(id, &result);
        bench.runtime.exec_finished(id, &result);
    }
    let status = bench.status("subject");
    assert_eq!(status.exec_active, 0);
    assert_eq!(status.exec_total, 2);
    assert_eq!(status.exec_failed, 1);
    assert_eq!(status.exec_timed_out, 1);
    assert_eq!(status.exec_slowest_ms, duration_ms);
    assert_eq!(status.invocations_total, 4);
    assert_eq!(status.cpu_us_total, 0);
    assert_eq!(status.slow_handlers_total, 0);
}

#[test]
fn exec_wait_is_reported_after_the_handler_first_awaits_a_verb() {
    let mut bench = Bench::running(
        r"
zeno.action('mixed', {title = 'Mixed', pane = 'required'}, function(ctx)
    ctx.pane:close{operation = 'shut', await = true}
    return zeno.exec({'example'}).stdout
end)
",
    );
    let pane = bench.pane("otter");
    let call = Call { pane: Some(pane.id), ..Call::from(Caller::Cli) };
    bench.host.expect_exec(
        Duration::ZERO,
        ExecResult { exit_code: Some(0), stdout: b"continued".to_vec(), ..ExecResult::default() },
    );
    let Ran::Waits(run) = bench.runtime.start_action("subject.mixed", &call) else {
        panic!("the action should have awaited the verb");
    };
    assert_eq!(bench.runtime.waiting_process_runs().next(), None);
    bench.finish(1, zeno_verbs::Ending::done());
    assert_eq!(bench.runtime.waiting_process_runs().collect::<Vec<_>>(), [run]);
    let (id, result) = bench.host.take_exec().unwrap();
    bench.runtime.exec_finished(id, &result);
    let [(finished, ended)] = bench.runtime.take_finished().try_into().unwrap();
    assert_eq!(finished, run);
    assert_eq!(done(ended).stdout, "continued");
}

#[test]
fn a_program_s_arguments_and_options_may_be_settings() {
    let init = "zeno.action('run', { title = 'Run' }, function()
      zeno.exec(zeno.config.argv, zeno.config.options)
    end)";
    let mut bench = Bench::new();
    bench.host.expect_exec(Duration::ZERO, ExecResult::default());
    let mut given = PluginSettings::default();
    given.root.insert("argv".to_string(), json!(["make", "all"]));
    given.root.insert("options".to_string(), json!({ "cwd": "/work", "env": { "MODE": "fast" } }));
    bench.settings.plugins.insert("user".to_string(), given);
    bench.load(&[PluginSource::user(&[("init.lua", init)]).unwrap()]);
    bench.runtime.start_action("user.run", &Call::from(Caller::Cli));
    let (_, asked) = bench.host.exec_requests().pop().expect("one program");
    assert_eq!(asked.argv, ["make", "all"]);
    assert_eq!(asked.cwd.as_deref(), Some("/work"));
    assert_eq!(asked.env.into_iter().collect::<Vec<_>>(), [("MODE".into(), "fast".into())]);
}
