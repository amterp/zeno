//! The offline test runner behind `zeno plugin test` (`docs/lua-plugins.md`, section 15.2).
//!
//! Each `tests/*.lua` file of a plugin runs in a state of its own, and each `t.case` in it gets
//! a fresh [`Runtime`](crate::Runtime) holding the plugin, a fake clock, a store in memory and a
//! host that records. Nothing sleeps, and nothing reaches the network or the disk.

mod fixtures;
mod forwards;
mod group_log;
mod harness;
mod host;
mod io;
mod library;
mod lists;
mod overlays;
mod pane_text;
mod pane_type;
mod project;
mod typed;

use mlua::chunk::ChunkMode;

pub use fixtures::{FixtureGroup, FixturePane, FixtureWorld, GroupHome, Member};
pub use group_log::GroupLog;
pub use harness::Harness;
pub use host::{Drawn, Record, Recorded, RecordingHost, Submission};
pub use io::SpawnFixtureEvent;
pub use pane_text::PaneRows;

use crate::host::{Json, ProgramId};
use crate::loader::PluginSource;
use crate::runtime::describe;

/// The id of a program no state started.
pub const fn program(number: u64) -> ProgramId {
    ProgramId { number, ..ProgramId::OF_NO_STATE }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaseReport {
    pub name: String,
    /// Why the case failed, if it did.
    pub error: Option<String>,
    /// What the case printed.
    pub output: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileReport {
    pub file: String,
    pub cases: Vec<CaseReport>,
    /// An error outside every case: the file did not compile, or raised between cases.
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub plugin: String,
    pub files: Vec<FileReport>,
    /// Where the tests were looked for, which a run that found no case names.
    pub looked: String,
}

impl Report {
    fn cases(&self) -> impl Iterator<Item = &CaseReport> {
        self.files.iter().flat_map(|file| file.cases.iter())
    }

    pub fn passed_cases(&self) -> usize {
        self.cases().filter(|case| case.error.is_none()).count()
    }

    pub fn failed_cases(&self) -> usize {
        self.cases().filter(|case| case.error.is_some()).count()
    }

    /// Whether every case passed, no file failed outside a case, and at least one case ran. A
    /// run that checked nothing has not passed.
    pub fn passed(&self) -> bool {
        self.failed_cases() == 0
            && self.passed_cases() > 0
            && self.files.iter().all(|file| file.error.is_none())
    }

    /// One line per case, then the count.
    pub fn render(&self) -> String {
        let mut lines = Vec::new();
        for file in &self.files {
            for case in &file.cases {
                let verdict = if case.error.is_some() { "FAIL" } else { "ok  " };
                lines.push(format!("{verdict}  {}: {}", file.file, case.name));
                if let Some(error) = &case.error {
                    lines.extend(error.lines().map(|line| format!("      {line}")));
                    lines.extend(case.output.iter().map(|line| format!("      printed: {line}")));
                }
            }
            if let Some(error) = &file.error {
                lines.push(format!("FAIL  {}", file.file));
                lines.extend(error.lines().map(|line| format!("      {line}")));
            }
        }
        if self.passed_cases() + self.failed_cases() == 0 {
            lines.push(format!("No test ran: found no t.case in {}.", self.looked));
        } else {
            lines.push(format!("{} passed, {} failed", self.passed_cases(), self.failed_cases()));
        }
        lines.join("\n") + "\n"
    }

    pub fn to_json(&self) -> Json {
        serde_json::json!({
            "plugin": self.plugin,
            "ok": self.passed(),
            "passed": self.passed_cases(),
            "failed": self.failed_cases(),
            "files": self.files.iter().map(|file| serde_json::json!({
                "file": file.file,
                "error": file.error,
                "cases": file.cases.iter().map(|case| serde_json::json!({
                    "name": case.name,
                    "ok": case.error.is_none(),
                    "error": case.error,
                    "output": case.output,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }
}

/// Runs every `tests/*.lua` file of a plugin.
pub fn run(source: &PluginSource) -> Report {
    let tests: Vec<(&str, &str)> = source.tests().collect();
    run_files(source, &tests, format!("`{}`'s tests/*.lua", source.id()))
}

/// Runs the test files given, each as its name and its text, against a plugin; `looked` says
/// where they came from.
pub fn run_files(source: &PluginSource, tests: &[(&str, &str)], looked: String) -> Report {
    let files = tests
        .iter()
        .map(|(file, text)| {
            let (cases, error) = run_file(source, file, text);
            FileReport { file: (*file).to_string(), cases, error }
        })
        .collect();
    Report { plugin: source.id().to_string(), files, looked }
}

fn run_file(source: &PluginSource, file: &str, text: &str) -> (Vec<CaseReport>, Option<String>) {
    let (lua, shared) = match library::new_state(source) {
        Ok(state) => state,
        Err(error) => return (Vec::new(), Some(describe(&error))),
    };
    let ran = lua.load(text).set_name(format!("@{file}")).set_mode(ChunkMode::Text).exec();
    let cases =
        std::mem::take(&mut zeno_core::diagnostics::poison::lock(&shared, "plugin.test").cases);
    (cases, ran.err().map(|error| describe(&error)))
}

#[cfg(test)]
pub(crate) fn reference_library_names(source: &PluginSource) -> std::collections::BTreeSet<String> {
    let (lua, _) = library::new_state(source).unwrap();
    let table: mlua::Table = lua.load("return require('zeno.test')").eval().unwrap();
    table.pairs::<String, mlua::Value>().map(|pair| format!("t.{}", pair.unwrap().0)).collect()
}
