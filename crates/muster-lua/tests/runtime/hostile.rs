//! A hostile plugin beside a healthy one (`docs/lua-plugins.md`, section 15.3): whatever the
//! hostile one does, the healthy one's listener still runs and the damage is reported.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use muster_lua::host::{Clock, FakeClock, Settings};
use muster_lua::runtime::Health;
use muster_lua::store::MemoryStore;
use muster_lua::testing::RecordingHost;
use muster_lua::{Limits, Runtime};
use serde_json::json;

use crate::bench::{Bench, healthy, plugin};

fn small() -> Limits {
    Limits { handler_instructions: 500_000, memory_bytes: 4 * 1024 * 1024, ..Limits::default() }
}

/// Loads the hostile listener beside the healthy plugin and reports facts `times` times.
fn beside_healthy(hostile: &str, times: usize) -> Bench {
    let mut bench = Bench::with(small(), MemoryStore::new());
    let hostile = format!("muster.on('pane.facts', function(ev) {hostile} end)");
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
    assert!(status.disabled[0].last_error.contains("500000 instructions"), "{status:?}");
    assert_eq!(bench.logged("plugin.handler.timeout").len(), 1);
    assert_eq!(bench.logged("plugin.handler.timeout")[0]["limit"], "instructions");
    assert_eq!(bench.logged("plugin.handler.disabled").len(), 1);
}

#[test]
fn an_endless_loop_is_interrupted_and_its_handler_stopped() {
    assert_stopped_for_instructions(&beside_healthy("while true do end", 7));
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
        assert_eq!(bench.logged("plugin.memory_exceeded").len(), 1);
    }
}

#[test]
fn a_store_filled_to_its_limit_refuses_the_next_write() {
    let mut bench = beside_healthy(
        "for n = 1, 100 do \
           local ok, why = muster.store:set('key' .. n, string.rep('x', 60000)) \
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
        &[plugin("slow", "muster.on('resync', function() while true do end end)")],
        &Settings::default(),
    );
    runtime.deliver(muster_lua::host::Observation::new(
        muster_lua::host::Kind::Resync,
        muster_lua::host::Subject::None,
        0,
    ));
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
    let init = format!("{WORK}\nmuster.on('resync', function() {WORK} end)");
    runtime.load(&[plugin("busy", &init)], &Settings::default());
    assert_eq!(runtime.status()[0].health, Health::Ok, "{:?}", runtime.status()[0].problem);
    runtime.deliver(muster_lua::host::Observation::new(
        muster_lua::host::Kind::Resync,
        muster_lua::host::Subject::None,
        0,
    ));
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
        Arc::new(muster_lua::host::SystemClock::new()),
        Box::new(MemoryStore::new()),
        Limits {
            handler_instructions: u64::MAX,
            handler_cpu: Duration::from_hours(1),
            ..Limits::default()
        },
    );
    let interrupts = Arc::new(muster_lua::Interrupts::default());
    runtime.use_interrupts(Arc::clone(&interrupts));
    let log = runtime.capture_log();
    runtime.load(
        &[plugin(
            "slow",
            "muster.on('resync', function() while true do end end) \
             muster.on('resync', function() print('second') end)",
        )],
        &Settings::default(),
    );
    let slow = muster_lua::host::PluginId::new("slow").unwrap();
    let stopping = {
        let interrupts = Arc::clone(&interrupts);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            interrupts.stop(&slow);
        })
    };
    let started = std::time::Instant::now();
    runtime.deliver(muster_lua::host::Observation::new(
        muster_lua::host::Kind::Resync,
        muster_lua::host::Subject::None,
        0,
    ));
    stopping.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10), "the loop was stopped");
    let log = log.lock().unwrap();
    assert!(log.iter().all(|record| record.event != "plugin.handler.error"), "not a failure");
    assert!(
        log.iter().all(|record| record.fields.get("text").is_none_or(|text| text != "second")),
        "the queued handler did not run"
    );
}
