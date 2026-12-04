//! Running the executables a harness directory ships for what a list of commands cannot say
//! (`[helpers]` in its `adapter.toml`), under one contract: no arguments but `--dry-run` for an
//! install, the CLI's environment with the harness and its directory added, the directory as the
//! working directory, and a time limit after which the helper and everything it started are
//! stopped.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use muster_adapters::directory::INSTALL_HELPER_LIMIT;
use muster_adapters::install::shell_word;
use muster_detect::DirectoryAdapter;
use serde_json::json;

use crate::Trouble;
use crate::environment::muster_home;

/// Runs `helper` for the harness `id` whose directory is `directory`, and says what it printed,
/// or stops it and says nothing once it has run for `limit`.
pub(super) fn run(
    environment: &BTreeMap<String, String>,
    id: &str,
    directory: &Path,
    helper: &Path,
    args: &[&str],
    limit: Duration,
) -> io::Result<Option<Output>> {
    let mut command = Command::new(helper);
    command
        .args(args)
        .current_dir(directory)
        .env_clear()
        .envs(environment)
        .env("MUSTER_HARNESS", id)
        .env("MUSTER_HARNESS_DIR", directory);
    if let Some(home) = muster_home(environment) {
        command.env("MUSTER_HOME", home);
    }
    super::run_within(&mut command, limit)
}

/// Installs the adapter in `found` through its install helper, or with `dry_run` prints what the
/// helper says it would run.
#[allow(clippy::too_many_arguments)]
pub(super) fn install(
    id: &str,
    found: &DirectoryAdapter,
    helper: &Path,
    dry_run: bool,
    json: bool,
    environment: &BTreeMap<String, String>,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> Result<(), Trouble> {
    let display = &found.adapter.name;
    let directory = &found.directory;
    let then = found.adapter.plan(directory).then;
    let failure = found.adapter.failure_line(directory).map(|line| format!(" {line}"));
    let failure = failure.unwrap_or_default();
    let line = shell_word(&helper.display().to_string());
    if !json && !dry_run {
        let _ = writeln!(out, "$ {line}");
    }
    let args: &[&str] = if dry_run { &["--dry-run"] } else { &[] };
    let ran = run(environment, id, directory, helper, args, INSTALL_HELPER_LIMIT)
        .map_err(|error| {
            Trouble::Refused(format!(
                "{display}'s install helper {line} could not be run ({error}), so its adapter \
                 is not installed.{failure}"
            ))
        })?
        .ok_or_else(|| {
            Trouble::Refused(format!(
                "{display}'s install helper {line} had not finished after {}s and was stopped \
                 with everything it started, so {display}'s adapter may be only partly \
                 installed. A harness asking a question on its terminal, or waiting on the \
                 network, holds a helper this long; run it yourself, where you can see it.\
                 {failure}",
                INSTALL_HELPER_LIMIT.as_secs()
            ))
        })?;
    if !ran.status.success() {
        let _ = errors.write_all(&ran.stderr);
        let doing = if dry_run { "saying what it would run" } else { "installing" };
        return Err(Trouble::Refused(format!(
            "{display}'s install helper {line} failed ({}) {doing}, so {display}'s adapter is \
             not installed; what it said is above.{failure}",
            ran.status
        )));
    }
    let answer = |commands: Vec<String>, then: Vec<String>, ran: bool| {
        json!({
            "harness": id,
            "commands": commands,
            "ran": ran,
            "then": then,
            "directory": directory.display().to_string(),
        })
    };
    if dry_run {
        let said = String::from_utf8_lossy(&ran.stdout);
        let (notes, commands): (Vec<&str>, Vec<&str>) = said
            .lines()
            .filter(|line| !line.trim().is_empty())
            .partition(|line| line.starts_with('#'));
        let notes = notes.iter().map(|note| note.trim_start_matches('#').trim_start().to_string());
        let then: Vec<String> = notes.chain(then).collect();
        let commands: Vec<String> = commands.into_iter().map(str::to_string).collect();
        let _ = if json {
            writeln!(out, "{}", answer(commands, then, false))
        } else {
            // Commented, so the whole answer pastes into a shell and runs only the commands.
            let then = then.iter().map(|line| format!("# {line}"));
            writeln!(out, "{}", commands.into_iter().chain(then).collect::<Vec<_>>().join("\n"))
        };
        return Ok(());
    }
    let _ = if json { errors.write_all(&ran.stdout) } else { out.write_all(&ran.stdout) };
    let _ = errors.write_all(&ran.stderr);
    let _ = if json {
        writeln!(out, "{}", answer(vec![line], then, true))
    } else {
        writeln!(out, "{}", then.join("\n"))
    };
    Ok(())
}
