//! `muster telemetry`: what the usage records on this machine add up to, and deleting them.
//!
//! Read from the files themselves (`muster_core::telemetry`), so only `sync` needs a window.

mod render;
mod sources;
mod summary;

use std::collections::BTreeMap;
use std::io::{self, BufWriter, ErrorKind, Write};
use std::ops::ControlFlow;

use clap::{Subcommand, ValueEnum};
use muster_core::diagnostics::clock;
use muster_core::telemetry::{Envelope, Role, Skipped};
use muster_proto::{Request, SyncTelemetry, TelemetrySyncedMachine, request, response};
use serde::Serialize;
use serde_json::json;

use crate::{Trouble, dial};
use sources::Machine;
use summary::{Detections, Summary, Tally};

const DAY_MS: u64 = 86_400_000;

#[derive(Clone, Debug, Subcommand)]
pub enum TelemetryTask {
    /// What is used and what is not, who runs which commands, and what fails
    Summary {
        /// Only the last while: 30d, 12h. Everything held, without it
        #[arg(long = "since", value_name = "DURATION", value_parser = lookback_ms)]
        since_ms: Option<u64>,
        /// Only this machine's records: `local`, or an id that the summary names
        #[arg(long, value_name = "ID")]
        machine: Option<String>,
        /// One part in full, rather than the top of each. --json always holds every part
        #[arg(long)]
        by: Option<By>,
    },
    /// Every record as a line of JSON, with the machine it came from
    Export {
        /// Only the last while: 30d, 12h. Everything held, without it
        #[arg(long = "since", value_name = "DURATION", value_parser = lookback_ms)]
        since_ms: Option<u64>,
        /// Only this machine's records: `local`, or an id that `summary` names
        #[arg(long, value_name = "ID")]
        machine: Option<String>,
    },
    /// Have the app copy what is new on every SSH machine now, as it does by itself every 15 minutes
    Sync,
    /// Delete records from this machine, a whole month at a time
    #[command(group = clap::ArgGroup::new("which").required(true).args(["before_ms", "all"]))]
    Clear {
        /// Delete the months that ended longer ago than this: 90d
        #[arg(long = "before", value_name = "DURATION", value_parser = lookback_ms)]
        before_ms: Option<u64>,
        /// Delete every record
        #[arg(long)]
        all: bool,
        /// Only this machine's records: `local`, or an id that `summary` names
        #[arg(long, value_name = "ID")]
        machine: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum By {
    Action,
    Cli,
    Feature,
    Failure,
    Harness,
}

/// Days as well as what every other duration here takes: records are kept for months.
fn lookback_ms(typed: &str) -> Result<u64, String> {
    if let Some(days) = typed.strip_suffix('d')
        && days.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(days) = days.parse::<u64>()
    {
        return days.checked_mul(DAY_MS).ok_or_else(|| format!("`{typed}` is too long a time"));
    }
    let length = muster_core::duration::parse(typed).map_err(|_| {
        format!(
            "`{typed}` is not a duration: write a whole number and a unit, as in \"30d\" or \"12h\""
        )
    })?;
    u64::try_from(length.as_millis()).map_err(|_| format!("`{typed}` is too long a time"))
}

/// Where a command about the app goes, and how its answer is printed.
pub(crate) struct Asked<'a> {
    pub socket: Option<&'a str>,
    pub no_window: bool,
    pub environment: &'a BTreeMap<String, String>,
    pub json: bool,
}

pub(crate) fn run(
    task: &TelemetryTask,
    asked: &Asked,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let &Asked { environment, json, .. } = asked;
    let now_ms = u64::try_from(clock::wall_clock_millis()).unwrap_or_default();
    let ago = |ms: &Option<u64>| ms.map(|ms| now_ms.saturating_sub(ms));
    let done = match task {
        TelemetryTask::Summary { since_ms, machine, by } => {
            summarize(environment, ago(since_ms), machine.as_deref()).map(|summary| {
                if json { as_json(&summary) } else { render::summary(&summary, *by) }
            })
        }
        TelemetryTask::Export { since_ms, machine } => {
            export(environment, ago(since_ms), machine.as_deref(), out).map(|skipped| {
                if skipped > 0 {
                    let _ = writeln!(errors, "{}", render::skipped(skipped));
                }
                String::new()
            })
        }
        TelemetryTask::Sync => sync(asked, out),
        TelemetryTask::Clear { before_ms, all: _, machine } => {
            clear(environment, ago(before_ms), machine.as_deref(), json)
        }
    };
    crate::finish(done, json, out, errors)
}

fn summarize(
    environment: &BTreeMap<String, String>,
    since_ms: Option<u64>,
    machine: Option<&str>,
) -> Result<Summary, Trouble> {
    let every = sources::machines(environment)?;
    let mut detections = Detections::default();
    for machine in &every {
        for file in machine.files()?.iter().filter(|file| file.role == Role::Daemon) {
            sources::each(file, |envelope| {
                detections.take(envelope);
                ControlFlow::Continue(())
            })?;
        }
    }
    let chosen = sources::chosen(every, machine)?;
    let mut tally = Tally::new(&detections, since_ms);
    for machine in &chosen {
        let skipped = each_event(machine, since_ms, |role, envelope| {
            tally.take(&machine.name, role, envelope);
            ControlFlow::Continue(())
        })?;
        tally.skip(skipped);
    }
    Ok(tally.finish(chosen.into_iter().map(|machine| machine.name).collect()))
}

/// Goes through one machine's events since `since_ms`, and says how many lines could not be read.
fn each_event(
    machine: &Machine,
    since_ms: Option<u64>,
    mut take: impl FnMut(Role, Envelope) -> ControlFlow<()>,
) -> Result<Skipped, Trouble> {
    let mut skipped = Skipped::default();
    for file in machine.files()? {
        if since_ms.is_some_and(|since_ms| file.ended_before(since_ms)) {
            continue;
        }
        let mut stopped = false;
        skipped += sources::each(&file, |envelope| {
            if since_ms.is_some_and(|since_ms| envelope.ts_ms < since_ms) {
                return ControlFlow::Continue(());
            }
            let flow = take(file.role, envelope);
            stopped = flow.is_break();
            flow
        })?;
        if stopped {
            break;
        }
    }
    Ok(skipped)
}

#[derive(Serialize)]
struct Exported<'a> {
    machine: &'a str,
    #[serde(flatten)]
    envelope: &'a Envelope,
}

fn export(
    environment: &BTreeMap<String, String>,
    since_ms: Option<u64>,
    machine: Option<&str>,
    out: &mut impl Write,
) -> Result<u64, Trouble> {
    let mut out = BufWriter::new(out);
    let mut skipped = Skipped::default();
    let mut written = Ok(());
    for machine in sources::chosen(sources::machines(environment)?, machine)? {
        skipped += each_event(&machine, since_ms, |_, envelope| {
            written = line(&mut out, &Exported { machine: &machine.name, envelope: &envelope });
            if written.is_ok() { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
        })?;
        if written.is_err() {
            break;
        }
    }
    match written.and_then(|()| out.flush()) {
        // Whatever reads this has all it wanted, as `head` does.
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(0),
        Err(error) => Err(Trouble::Refused(format!("the export stopped partway: {error}"))),
        Ok(()) => Ok(skipped.total()),
    }
}

fn line(out: &mut impl Write, exported: &Exported) -> io::Result<()> {
    serde_json::to_writer(&mut *out, exported)?;
    out.write_all(b"\n")
}

/// Prints what came of each machine itself, since some may have worked when others did not.
fn sync(asked: &Asked, out: &mut impl Write) -> Result<String, Trouble> {
    const THE_APP_COPIES: &str = "The Muster app is what copies usage records from other machines, \
                                  so this needs it running.";
    if asked.no_window {
        return Err(Trouble::Refused(THE_APP_COPIES.to_string()));
    }
    let request = Request::new(request::Payload::SyncTelemetry(SyncTelemetry {}));
    let answer =
        dial::ask(&request, asked.socket, asked.environment).map_err(|trouble| match trouble {
            Trouble::NoWindow { reason, .. } => {
                Trouble::Unreachable(format!("{reason} {THE_APP_COPIES}"))
            }
            other => other,
        })?;
    let Some(response::Payload::TelemetrySynced(synced)) = &answer.payload else {
        return crate::render::answer(&answer, asked.json);
    };
    let text =
        if asked.json { synced_json(&synced.machines) } else { render::synced(&synced.machines) };
    let failed = synced.machines.iter().filter(|machine| !machine.problem.is_empty()).count();
    if failed == 0 {
        return Ok(text);
    }
    let _ = writeln!(out, "{text}");
    Err(Trouble::Refused(format!(
        "not everything was copied from {failed} of {} machines.",
        synced.machines.len()
    )))
}

fn synced_json(machines: &[TelemetrySyncedMachine]) -> String {
    let machines: Vec<_> = machines
        .iter()
        .map(|synced| {
            let mut row = json!({
                "daemon_id": synced.daemon_id,
                "machine": synced.machine,
                "event_count": synced.events,
                "bytes": synced.bytes,
            });
            if !synced.problem.is_empty() {
                row["problem"] = json!(synced.problem);
            }
            row
        })
        .collect();
    json!({ "synced": machines }).to_string()
}

/// What was deleted from one machine's records.
#[derive(Debug, Serialize)]
struct Cleared {
    machine: String,
    file_count: usize,
    bytes: u64,
    #[serde(skip)]
    local: bool,
}

fn clear(
    environment: &BTreeMap<String, String>,
    before_ms: Option<u64>,
    machine: Option<&str>,
    json: bool,
) -> Result<String, Trouble> {
    let mut cleared = Vec::new();
    for machine in sources::chosen(sources::machines(environment)?, machine)? {
        let deleted = machine.delete(before_ms)?;
        if !deleted.is_empty() {
            cleared.push(Cleared {
                local: machine.is_local(),
                machine: machine.name,
                file_count: deleted.len(),
                bytes: deleted.iter().map(|file| file.bytes).sum(),
            });
        }
    }
    if !json {
        return Ok(render::cleared(&cleared));
    }
    let mut answer = json!({ "deleted": cleared });
    if let Some(note) = render::comes_back(&cleared) {
        answer["note"] = json!(note);
    }
    Ok(answer.to_string())
}

fn as_json(summary: &Summary) -> String {
    serde_json::to_string(summary).expect("a summary has only text for keys")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lookback_takes_days_and_every_unit_a_duration_does() {
        assert_eq!(lookback_ms("30d"), Ok(30 * DAY_MS));
        assert_eq!(lookback_ms("12h"), Ok(DAY_MS / 2));
        for wrong in ["30", "d", "-1d", "+1d", "1.5d", "1w", "99999999999999999999d"] {
            assert!(lookback_ms(wrong).is_err(), "{wrong}");
        }
        assert!(lookback_ms("999999999999999d").is_err());
    }
}
