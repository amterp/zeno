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

use serde_json::json;
use zeno_adapters::directory::{
    COPY_DIFFERS, COPY_MATCHES, DIFFERS_LIMIT, Helper, INSTALL_HELPER_LIMIT, LEFT_ALONE,
    NOT_INSTALLED, REFRESH_LIMIT,
};
use zeno_adapters::install::shell_word;
use zeno_detect::DirectoryAdapter;

use super::copies::{self, By, Copy};
use crate::Trouble;
use crate::environment::zeno_home;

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
    // Absolute before the working directory moves, or a relative ZENO_HOME names nothing from
    // inside it. Not canonical: a link such as ~/.zeno/extras keeps the path stable across an
    // update.
    let directory = &std::path::absolute(directory)?;
    let helper = std::path::absolute(helper)?;
    let mut command = Command::new(helper);
    command
        .args(args)
        .current_dir(directory)
        .env_clear()
        .envs(environment)
        .env("ZENO_HARNESS", id)
        .env("ZENO_HARNESS_DIR", directory);
    if let Some(home) = zeno_home(environment) {
        command.env("ZENO_HOME", std::path::absolute(home)?);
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
    // Written down for the window to read; a failed check leaves nothing to say there.
    let _ = check(id, found, environment, By::Person);
    let _ = if json {
        writeln!(out, "{}", answer(vec![line], then, true))
    } else {
        writeln!(out, "{}", then.join("\n"))
    };
    Ok(())
}

/// Asks `found`'s `differs` helper whether the harness's copy of the adapter differs, and writes
/// the answer down for a window to read, as asked `by` a person or the launch refresh. None when
/// the directory ships no such helper.
pub(super) fn check(
    id: &str,
    found: &DirectoryAdapter,
    environment: &BTreeMap<String, String>,
    by: By,
) -> Option<Result<Copy, String>> {
    let helper = found.adapter.helper(&found.directory, Helper::Differs)?;
    Some(probe_copy(id, found, &helper, environment).inspect(|copy| {
        write_down(id, found, *copy, false, environment, by);
    }))
}

pub(super) fn probe_copy(
    id: &str,
    found: &DirectoryAdapter,
    helper: &Path,
    environment: &BTreeMap<String, String>,
) -> Result<Copy, String> {
    let display = &found.adapter.name;
    let line = shell_word(&helper.display().to_string());
    match run(environment, id, &found.directory, helper, &[], DIFFERS_LIMIT) {
        Err(error) => Err(format!("{display}'s differs helper {line} could not be run ({error})")),
        Ok(None) => Err(format!(
            "{display}'s differs helper {line} had not finished after {}s and was stopped",
            DIFFERS_LIMIT.as_secs()
        )),
        Ok(Some(ran)) => match ran.status.code() {
            Some(COPY_MATCHES) => Ok(Copy::Matches),
            Some(COPY_DIFFERS) => Ok(Copy::Differs),
            Some(NOT_INSTALLED) => Ok(Copy::None),
            _ => Err(format!(
                "{display}'s differs helper {line} failed ({}: {})",
                ran.status,
                String::from_utf8_lossy(&ran.stderr).trim()
            )),
        },
    }
}

fn write_down(
    id: &str,
    found: &DirectoryAdapter,
    copy: Copy,
    refreshed: bool,
    environment: &BTreeMap<String, String>,
    by: By,
) {
    let Some(home) = zeno_home(environment) else { return };
    let _ = copies::record(
        Path::new(&home),
        id,
        &found.adapter.name,
        &found.directory,
        copy,
        refreshed,
        by,
    );
}

/// Refreshes the harness's copy of the adapter in `found` when its `differs` helper says the copy
/// differs, and checks it no longer does afterwards. What happened, in a line, or why it failed.
pub(super) fn refresh(
    id: &str,
    found: &DirectoryAdapter,
    environment: &BTreeMap<String, String>,
    by: By,
) -> Result<String, String> {
    let display = &found.adapter.name;
    let not_refreshed = format!(
        "so {display}'s adapter was not refreshed. Its copy may still be old; `zeno window` \
         says when it differs. Run `zeno harness refresh {id}` from a terminal to see why."
    );
    let checked = check(id, found, environment, by)
        .ok_or_else(|| format!("{display}'s adapter has no differs helper"))?;
    match checked.map_err(|reason| format!("{reason}, {not_refreshed}"))? {
        Copy::None => {
            return Ok(format!("{display}'s adapter is not installed; nothing to refresh."));
        }
        Copy::Matches => {
            return Ok(format!("{display}'s copy of the adapter matches this Zeno's."));
        }
        Copy::Differs => {}
    }
    let helper = found
        .adapter
        .helper(&found.directory, Helper::Refresh)
        .ok_or_else(|| format!("{display}'s adapter has no refresh helper"))?;
    let line = shell_word(&helper.display().to_string());
    let ran = run(environment, id, &found.directory, &helper, &[], REFRESH_LIMIT)
        .map_err(|error| format!("{line} could not be run ({error}), {not_refreshed}"))?
        .ok_or_else(|| {
            format!(
                "{line} had not finished after {}s and was stopped with everything it started, \
                 {not_refreshed}",
                REFRESH_LIMIT.as_secs()
            )
        })?;
    let said = String::from_utf8_lossy(&ran.stdout).trim().to_string();
    let said_or = |otherwise: String| if said.is_empty() { otherwise } else { said.clone() };
    match ran.status.code() {
        Some(0) => {}
        Some(NOT_INSTALLED) => {
            // Else the window goes on saying the copy differs, and pointing back here.
            write_down(id, found, Copy::None, false, environment, by);
            return Ok(said_or(format!(
                "{display}'s adapter is not installed; nothing to refresh."
            )));
        }
        Some(LEFT_ALONE) => {
            return Ok(said_or(format!("{display}'s refresh left its copy alone.")));
        }
        _ => {
            return Err(format!(
                "{line} failed ({}: {}), {not_refreshed}",
                ran.status,
                String::from_utf8_lossy(&ran.stderr).trim()
            ));
        }
    }
    match check(id, found, environment, by) {
        Some(Ok(Copy::Matches)) => {
            write_down(id, found, Copy::Matches, true, environment, by);
            Ok(said_or(format!("{display}'s adapter refreshed; restart {display} to load it.")))
        }
        Some(Ok(_)) => Err(format!(
            "{display}'s refresh reported success, but its copy still differs from this \
             Zeno's. Run `zeno harness install {id}`."
        )),
        Some(Err(reason)) => Err(format!("{reason} after a refresh, {not_refreshed}")),
        None => Err(format!("{display}'s adapter has no differs helper")),
    }
}
