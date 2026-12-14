use std::collections::VecDeque;
use std::time::Duration;

use crate::host::{ExecResult, Json, JsonMap, PluginSettings};

const SLOW_HANDLER_MS: &str = "slow_handler_ms";
const DEFAULT_SLOW_HANDLER_MS: u64 = 25;
const RECENT_ERRORS_LIMIT: usize = 10;
const ERROR_HANDLER_BYTES: usize = 256;
const ERROR_MESSAGE_BYTES: usize = 1024;
const ERROR_TRACEBACK_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentError {
    pub at_ms: u64,
    pub handler: String,
    pub message: String,
    pub traceback: String,
}

#[derive(Default)]
pub(crate) struct Counters {
    pub(crate) invocations_total: u64,
    pub(crate) errors_total: u64,
    pub(crate) breaker_trips_total: u64,
    pub(crate) slow_handlers_total: u64,
    pub(crate) cpu_us_total: u64,
    pub(crate) cpu_us_max: u64,
    pub(crate) memory_peak_bytes: u64,
    pub(crate) exec_total: u64,
    pub(crate) exec_failed: u64,
    pub(crate) exec_timed_out: u64,
    pub(crate) exec_slowest_ms: u64,
    pub(crate) intents_called: u64,
    pub(crate) intents_refused: u64,
    pub(crate) recent_errors: VecDeque<RecentError>,
}

impl Counters {
    pub(crate) fn handler_step(&mut self, cpu: Duration, slow: bool) {
        let cpu_us = cpu.as_micros().try_into().unwrap_or(u64::MAX);
        self.invocations_total += 1;
        self.cpu_us_total = self.cpu_us_total.saturating_add(cpu_us);
        self.cpu_us_max = self.cpu_us_max.max(cpu_us);
        self.slow_handlers_total += u64::from(slow);
    }

    pub(crate) fn observe_memory(&mut self, memory_bytes: usize) {
        self.memory_peak_bytes = self.memory_peak_bytes.max(memory_bytes as u64);
    }

    pub(crate) fn error(
        &mut self,
        at_ms: u64,
        handler: &str,
        message: &str,
        error: Option<&mlua::Error>,
    ) {
        self.errors_total += 1;
        if self.recent_errors.len() == RECENT_ERRORS_LIMIT {
            self.recent_errors.pop_front();
        }
        self.recent_errors.push_back(RecentError {
            at_ms,
            handler: bounded(handler, ERROR_HANDLER_BYTES),
            message: bounded(message, ERROR_MESSAGE_BYTES),
            traceback: bounded(error.map_or("", traceback), ERROR_TRACEBACK_BYTES),
        });
    }

    pub(crate) fn exec_finished(&mut self, result: &ExecResult) {
        self.exec_failed += u64::from(!result.ok());
        self.exec_timed_out += u64::from(result.timed_out);
        self.exec_slowest_ms = self.exec_slowest_ms.max(result.duration_ms);
    }
}

pub(crate) fn slow_handler_threshold(config: &JsonMap) -> Duration {
    Duration::from_millis(
        config.get(SLOW_HANDLER_MS).and_then(Json::as_u64).unwrap_or(DEFAULT_SLOW_HANDLER_MS),
    )
}

pub(crate) fn just_changed_threshold(
    before: Option<&PluginSettings>,
    after: Option<&PluginSettings>,
) -> bool {
    let empty = PluginSettings::default();
    let (before, after) = (before.unwrap_or(&empty), after.unwrap_or(&empty));
    let ordinary = |(key, _): &(&String, &Json)| key.as_str() != SLOW_HANDLER_MS;
    before.root.get(SLOW_HANDLER_MS) != after.root.get(SLOW_HANDLER_MS)
        && before.panes == after.panes
        && before.root.iter().filter(ordinary).eq(after.root.iter().filter(ordinary))
}

fn bounded(text: &str, limit_bytes: usize) -> String {
    text[..text.floor_char_boundary(limit_bytes)].to_owned()
}

fn traceback(error: &mlua::Error) -> &str {
    match error {
        mlua::Error::CallbackError { traceback, .. } => traceback,
        mlua::Error::RuntimeError(message) => {
            message.find("\nstack traceback:").map_or("", |at| &message[at + 1..])
        }
        _ => "",
    }
}
