//! A hostile plugin beside a healthy one (`docs/lua-plugins.md`, section 15.3): whatever the
//! hostile one does, the healthy one's listener still runs and the damage is reported.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::json;
use zeno_lua::host::{Clock, FakeClock, Kind, Observation, Settings, Subject};
use zeno_lua::loader::{Layer, PluginSource};
use zeno_lua::runtime::{Call, Caller, Health};
use zeno_lua::store::MemoryStore;
use zeno_lua::testing::RecordingHost;
use zeno_lua::{Limits, Runtime};

use crate::bench::{Bench, healthy, plugin};

fn small() -> Limits {
    Limits { handler_instructions: 500_000, memory_bytes: 4 * 1024 * 1024, ..Limits::default() }
}

/// Loads the hostile listener beside the healthy plugin and reports facts `times` times.
fn beside_healthy(hostile: &str, times: usize) -> Bench {
    let mut bench = Bench::with(small(), MemoryStore::new());
    let hostile = format!("zeno.on('pane.facts', function(ev) {hostile} end)");
    bench.load(&[plugin("hostile", &hostile), healthy()]);
    assert!(bench.loaded("hostile") && bench.loaded("healthy"));
    let otter = bench.pane("otter");
    for _ in 0..times {
        bench.facts(&otter, json!({}));
    }
    assert_eq!(bench.stored("healthy")["global"]["heard"], json!(times));
    bench
}

fn assert_stopped_for_instructions(bench: &Bench) {
    let status = bench.status("hostile");
    assert_eq!(status.health, Health::Degraded);
    assert_eq!(status.disabled.len(), 1, "{status:?}");
    assert_eq!(status.disabled[0].failures, 5);
    assert_eq!(status.invocations_total, 5);
    assert_eq!(status.errors_total, 5);
    assert_eq!(status.breaker_trips_total, 1);
    assert!(status.disabled[0].last_error.contains("500000 instructions"), "{status:?}");
    assert!(status.disabled[0].last_error.contains("init.lua:1"), "{status:?}");
    assert_eq!(bench.logged("plugin.handler.timeout").len(), 1);
    assert_eq!(bench.logged("plugin.handler.timeout")[0]["limit"], "instructions");
    assert_eq!(bench.logged("plugin.handler.disabled").len(), 1);
}

#[test]
fn an_endless_loop_is_interrupted_and_its_handler_stopped() {
    assert_stopped_for_instructions(&beside_healthy("while true do end", 7));
}

#[test]
fn a_budget_exhausted_while_loading_names_the_running_line() {
    let limits = Limits { init_instructions: 500_000, ..small() };
    let mut bench = Bench::with(limits, MemoryStore::new());
    bench.load(&[plugin("hostile", "local ready = true\nwhile ready do end\n")]);
    let status = bench.status("hostile");
    let problem = status.problem.expect("the plugin did not load");
    assert!(problem.contains("init.lua:2"), "{problem}");
    assert!(problem.contains("500000 instructions"), "{problem}");
    assert!(!problem.contains("the handler"), "{problem}");
}

#[test]
fn an_overrun_in_a_plugin_api_wrapper_names_the_plugin_line() {
    let limits = Limits { handler_instructions: 10_000, ..small() };
    let mut bench = Bench::with(limits, MemoryStore::new());
    bench.load(&[plugin(
        "hostile",
        "local guard = {}\n\
         for i = 1, 5000 do guard[i] = i end\n\
         zeno.on('pane.facts', function()\n\
           zeno.pane.focus('otter', { expect = guard })\n\
         end)",
    )]);
    assert!(bench.loaded("hostile"));
    let otter = bench.pane("otter");
    bench.facts(&otter, json!({}));

    let status = bench.status("hostile");
    let problem = &status.recent_errors[0].message;
    assert!(problem.contains("10000 instructions"), "{problem}");
    assert!(problem.contains("init.lua:4"), "{problem}");
}

/// Lua's pattern matching is C, where the instruction hook never fires, so a match that
/// backtracks over a long subject used to run until the daemon was killed. It is charged to the
/// same budget now, and a `pcall` around it gains nothing.
#[test]
fn a_pattern_match_that_backtracks_is_stopped_by_the_budget() {
    let slow = r#"("a"):rep(200000):find(("(.-)"):rep(8) .. "x")"#;
    assert_stopped_for_instructions(&beside_healthy(slow, 7));
    assert_stopped_for_instructions(&beside_healthy(
        &format!("while true do pcall(function() return {slow} end) end"),
        7,
    ));
}

#[test]
fn an_endless_loop_cannot_hide_inside_pcall() {
    assert_stopped_for_instructions(&beside_healthy(
        "while true do pcall(function() while true do end end) end",
        7,
    ));
    assert_stopped_for_instructions(&beside_healthy(
        "while true do xpcall(function() while true do end end, function(e) return e end) end",
        7,
    ));
    assert_stopped_for_instructions(&beside_healthy(
        "pcall(function() while true do end end) return 'fine'",
        7,
    ));
}

#[test]
fn an_endless_loop_cannot_hide_inside_a_coroutine() {
    assert_stopped_for_instructions(&beside_healthy(
        "coroutine.wrap(function() while true do end end)()",
        7,
    ));
    assert_stopped_for_instructions(&beside_healthy(
        "while true do coroutine.resume(coroutine.create(function() while true do end end)) end",
        7,
    ));
}

#[test]
fn a_plugin_past_its_memory_is_stopped_and_says_so() {
    for hostile in [
        "local kept = {} while true do kept[#kept + 1] = string.rep('x', 65536) .. #kept end",
        "local kept = {} while true do pcall(function() \
           kept[#kept + 1] = string.rep('x', 65536) .. #kept end) end",
    ] {
        let bench = beside_healthy(hostile, 3);
        let status = bench.status("hostile");
        assert_eq!(status.health, Health::Stopped, "{hostile}");
        assert!(status.problem.unwrap().contains("ran out of its 4 MiB of memory"));
        assert!(status.listeners.is_empty());
        assert_eq!(status.errors_total, 1);
        assert_eq!(status.recent_errors[0].message, "not enough memory");
        assert_eq!(bench.logged("plugin.memory_exceeded").len(), 1);
    }
}

#[test]
fn a_store_filled_to_its_limit_refuses_the_next_write() {
    let mut bench = beside_healthy(
        "for n = 1, 100 do \
           local ok, why = zeno.store:set('key' .. n, string.rep('x', 60000)) \
           if not ok then print(n, why) return end \
         end",
        1,
    );
    assert_eq!(bench.printed(), ["5\tstore_full"]);
    assert_eq!(bench.status("hostile").health, Health::Ok);
    assert!(bench.stored("hostile")["global"]["key4"].is_string());
}

/// A clock that moves a millisecond each time it is read, as a slow handler's would.
struct Ticking(AtomicU64);

impl Clock for Ticking {
    fn now_ms(&self) -> u64 {
        FakeClock::START_MS
    }

    fn monotonic(&self) -> Duration {
        Duration::from_millis(self.0.fetch_add(1, Ordering::SeqCst))
    }
}

fn resync() -> Observation {
    Observation::new(Kind::Resync, Subject::None, FakeClock::START_MS)
}

#[test]
fn a_handler_past_its_cpu_time_is_interrupted() {
    let mut runtime = Runtime::new(
        Box::new(RecordingHost::new()),
        Arc::new(Ticking(AtomicU64::new(0))),
        Box::new(MemoryStore::new()),
        Limits { handler_instructions: u64::MAX, ..Limits::default() },
    );
    let log = runtime.capture_log();
    runtime.load(
        &[plugin("slow", "zeno.on('resync', function() while true do end end)")],
        &Settings::default(),
    );
    runtime.deliver(resync());
    let log = log.lock().unwrap();
    let timeout = log.iter().find(|record| record.event == "plugin.handler.timeout").unwrap();
    assert_eq!(timeout.fields["limit"], "cpu");
}

/// A clock whose CPU time moves 50 ms on each reading, and whose other readings stand still.
struct SpendingCpu(AtomicU64);

impl Clock for SpendingCpu {
    fn now_ms(&self) -> u64 {
        FakeClock::START_MS
    }

    fn monotonic(&self) -> Duration {
        Duration::ZERO
    }

    fn thread_cpu(&self) -> Duration {
        Duration::from_millis(self.0.fetch_add(50, Ordering::SeqCst))
    }
}

#[test]
fn slow_steps_use_cpu_and_take_a_new_threshold_without_resetting_status() {
    let source = PluginSource::in_memory(
        "name = 'busy'\nversion = '1.0.0'\napi = '0.3'\n[settings]\n\
         slow_handler_ms = { type = 'int', optional = true, scope = 'root' }",
        &[("init.lua", "zeno.on('resync', function() end)")],
        Layer::Local,
    )
    .unwrap();
    let mut settings = Settings::default();
    let mut runtime = Runtime::new(
        Box::new(RecordingHost::new()),
        Arc::new(SpendingCpu(AtomicU64::new(0))),
        Box::new(MemoryStore::new()),
        Limits::default(),
    );
    let log = runtime.capture_log();
    runtime.load(&[source], &settings);
    assert_eq!(runtime.status()[0].health, Health::Ok);
    runtime.deliver(resync());
    runtime.deliver(resync());
    let status = &runtime.status()[0];
    assert_eq!(status.invocations_total, 2);
    assert_eq!(status.slow_handlers_total, 2);
    assert_eq!(status.cpu_us_total, 100_000);
    assert_eq!(status.cpu_us_max, 50_000);

    settings
        .plugins
        .entry("busy".into())
        .or_default()
        .root
        .insert("slow_handler_ms".into(), 50.into());
    runtime.configure(&settings);
    runtime.deliver(resync());
    let status = &runtime.status()[0];
    assert_eq!(status.invocations_total, 3);
    assert_eq!(status.slow_handlers_total, 2);
    assert_eq!(status.cpu_us_total, 150_000);
    assert_eq!(status.cpu_us_max, 50_000);
    let log = log.lock().unwrap();
    let slow: Vec<_> = log.iter().filter(|record| record.event == "plugin.slow_handler").collect();
    let [record] = slow.as_slice() else { panic!("expected one slow handler, got {slow:?}") };
    assert_eq!(record.fields["cpu_us"], "50000");
    assert_eq!(record.fields["slow_handler_ms"], "25");
    assert_eq!(record.fields["plugin"], "busy");
    assert!(record.fields["handler"].contains("resync"));
}

#[test]
fn status_keeps_the_latest_ten_handler_errors_until_code_changes() {
    let mut bench = Bench::running(
        "local n = 0
         local function fail() n = n + 1 error('failure ' .. n, 0) end
         for i = 1, 3 do zeno.on('resync', function() fail() end) end",
    );
    for _ in 0..4 {
        bench.clock.advance(Duration::from_millis(1));
        bench.tell(Kind::Resync);
    }
    let status = bench.status("subject");
    assert_eq!(status.errors_total, 12);
    assert_eq!(status.recent_errors.len(), 10);
    for (index, error) in status.recent_errors.iter().enumerate() {
        let failure = index + 3;
        assert_eq!(error.message, format!("failure {failure}"));
        assert_eq!(error.at_ms, FakeClock::START_MS + (failure as u64).div_ceil(3));
        assert!(error.handler.contains("resync"));
        assert!(error.traceback.contains("init.lua"), "{error:?}");
    }
    assert!(status.memory_peak_bytes >= status.memory_bytes as u64);
    bench.load(&[plugin("subject", "zeno.on('resync', function() end)")]);
    let status = bench.status("subject");
    assert_eq!(status.invocations_total, 0);
    assert_eq!(status.errors_total, 0);
    assert!(status.recent_errors.is_empty());
}

/// `init.lua` has 2 s of CPU time and a handler 250 ms (`docs/contracts.md`, section 5.13): the
/// same work that loads a plugin is too much for one of its handlers.
#[test]
fn a_load_has_more_cpu_time_than_a_handler() {
    const WORK: &str = "local n = 0 for i = 1, 60000 do n = n + i end";
    let mut runtime = Runtime::new(
        Box::new(RecordingHost::new()),
        Arc::new(SpendingCpu(AtomicU64::new(0))),
        Box::new(MemoryStore::new()),
        Limits::default(),
    );
    let log = runtime.capture_log();
    let init = format!("{WORK}\nzeno.on('resync', function() {WORK} end)");
    runtime.load(&[plugin("busy", &init)], &Settings::default());
    assert_eq!(runtime.status()[0].health, Health::Ok, "{:?}", runtime.status()[0].problem);
    runtime.deliver(resync());
    let log = log.lock().unwrap();
    let timeout = log.iter().find(|record| record.event == "plugin.handler.timeout").unwrap();
    assert_eq!(timeout.fields["limit"], "cpu");
}

/// A plugin another thread turns off has its running handler stopped at the next instruction
/// hook and none of its queued handlers run, so a disable takes effect while the handler runs.
#[test]
fn a_plugin_turned_off_from_another_thread_stops_mid_handler() {
    let mut runtime = Runtime::new(
        Box::new(RecordingHost::new()),
        Arc::new(zeno_lua::host::SystemClock::new()),
        Box::new(MemoryStore::new()),
        Limits {
            handler_instructions: u64::MAX,
            handler_cpu: Duration::from_hours(1),
            ..Limits::default()
        },
    );
    let interrupts = Arc::new(zeno_lua::Interrupts::default());
    runtime.use_interrupts(Arc::clone(&interrupts));
    let log = runtime.capture_log();
    runtime.load(
        &[plugin(
            "slow",
            "zeno.on('resync', function() while true do end end) \
             zeno.on('resync', function() print('second') end)",
        )],
        &Settings::default(),
    );
    let slow = zeno_lua::host::PluginId::new("slow").unwrap();
    let stopping = {
        let interrupts = Arc::clone(&interrupts);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            interrupts.stop(&slow);
        })
    };
    let started = std::time::Instant::now();
    runtime.deliver(resync());
    stopping.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10), "the loop was stopped");
    let log = log.lock().unwrap();
    assert!(log.iter().all(|record| record.event != "plugin.handler.error"), "not a failure");
    assert!(
        log.iter().all(|record| record.fields.get("text").is_none_or(|text| text != "second")),
        "the queued handler did not run"
    );
}

#[test]
fn an_error_never_repeats_the_selection_its_action_was_given() {
    let mut bench = Bench::running(
        "zeno.action('look_up', { title = 'Look up', when = { selection = true } }, function(ctx)
           error('no ticket in ' .. tostring(ctx.selection))
         end)",
    );
    let mut fail = |selection: Option<&str>| {
        let selection = selection.map(str::to_string);
        bench.runtime.run_action("subject.look_up", &Call { selection, ..Call::from(Caller::Omni) })
    };
    let failed = fail(Some("hunter2"));
    assert_eq!(
        (failed.exit, failed.stderr.as_str()),
        (1, "The action on the selected text failed.")
    );
    assert!(fail(None).stderr.contains("no ticket in nil"), "with nothing to hide it is whole");
    for _ in 0..4 {
        fail(Some("hunter2"));
    }
    let status = format!("{:?}", bench.status("subject"));
    assert!(status.contains("The action on the selected text failed."), "{status}");
    assert!(!status.contains("hunter2"), "{status}");
    for event in ["plugin.handler.error", "plugin.handler.disabled"] {
        let logged = format!("{:?}", bench.logged(event));
        assert!(logged.contains("The action on the selected text failed."), "{event}: {logged}");
        assert!(!logged.contains("hunter2"), "{event}: {logged}");
    }
}
