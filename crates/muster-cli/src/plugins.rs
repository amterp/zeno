//! `muster plugin check` and `muster plugin test`: a plugin's files read from this machine's
//! disk and judged here, by the runtime a daemon would load them into. Neither needs a daemon
//! or a window.

use std::io::Write;

use muster_lua::loader::PluginSource;

use crate::Trouble;
use crate::args::PluginTask;

/// Exits 0 when the plugin loads, or its tests pass, and 1 otherwise.
pub(crate) fn run(
    task: &PluginTask,
    json: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let (PluginTask::Check(path) | PluginTask::Test(path)) = task;
    let source = match PluginSource::from_path(path) {
        Ok(source) => source,
        Err(error) => return crate::report(&Trouble::Refused(error.to_string()), json, errors),
    };
    let (passed, text, document) = match task {
        PluginTask::Check(_) => {
            let checked = muster_lua::check::check(&source);
            (checked.ok(), checked.render(), checked.to_json())
        }
        PluginTask::Test(_) => {
            let report = muster_lua::testing::run(&source);
            (report.passed(), report.render(), report.to_json())
        }
    };
    let _ = if json { writeln!(out, "{document}") } else { write!(out, "{text}") };
    i32::from(!passed)
}
