//! A summary as a person reads it.

use std::fmt::Write as _;

use unicode_width::UnicodeWidthStr;
use zeno_core::diagnostics::clock::format_date;
use zeno_core::telemetry::Role;
use zeno_proto::TelemetrySyncedMachine;

use super::summary::{Callers, FeatureKind, Summary};
use super::{By, Cleared};

/// How many rows of each part are shown when all of them are.
const TOP: usize = 8;

const LINE_WIDTH: usize = 96;

pub(super) fn summary(summary: &Summary, by: Option<By>) -> String {
    let (Some(first), Some(last)) = (summary.first_event_ms, summary.last_event_ms) else {
        let mut said = "No usage records here to add up.".to_string();
        if summary.skipped_lines > 0 {
            let _ = write!(said, "\n{}", skipped(summary.skipped_lines));
        }
        return said;
    };
    let mut parts = vec![format!(
        "{} from {} to {} (UTC), on {}",
        counted(summary.event_count, "event"),
        date(first),
        date(last),
        summary.machines.join(", ")
    )];
    let top = if by.is_some() { usize::MAX } else { TOP };
    let wanted = |part: By| by.is_none_or(|by| by == part);
    if wanted(By::Action) {
        parts.push(actions(summary, top));
        parts.push(unused(summary));
    }
    if wanted(By::Cli) {
        parts.push(commands(summary, top));
    }
    if wanted(By::Feature) {
        parts.push(features(summary, top));
    }
    if wanted(By::Failure) {
        parts.push(failures(summary, top));
    }
    if wanted(By::Harness) {
        parts.push(harnesses(summary, top));
    }
    if by.is_none() {
        parts.push(snapshots(summary));
    }
    if summary.skipped_lines > 0 {
        parts.push(skipped(summary.skipped_lines));
    }
    parts.retain(|part| !part.is_empty());
    parts.join("\n\n")
}

pub(super) fn skipped(lines: u64) -> String {
    format!(
        "{} could not be read and {} not counted: cut short, or written by a newer Zeno.",
        counted(lines, "line"),
        if lines == 1 { "is" } else { "are" }
    )
}

/// What to know of deleting another machine's records here, when any were.
pub(super) fn comes_back(cleared: &[Cleared]) -> Option<&'static str> {
    cleared.iter().any(|machine| !machine.local).then_some(
        "Only this machine's copy of another machine's records is gone. Zeno copies back what \
         that machine still holds; run `zeno telemetry clear` there to delete it.",
    )
}

pub(super) fn cleared(cleared: &[Cleared]) -> String {
    if cleared.is_empty() {
        return "Nothing to delete.".to_string();
    }
    let mut lines: Vec<String> = cleared
        .iter()
        .map(|machine| {
            format!(
                "{}: deleted {}, {}",
                machine.machine,
                counted(machine.file_count as u64, "file"),
                size(machine.bytes)
            )
        })
        .collect();
    lines.extend(comes_back(cleared).map(str::to_string));
    lines.join("\n")
}

fn actions(summary: &Summary, top: usize) -> String {
    let rows = summary.actions.iter().map(|used| {
        let mut how: Vec<String> =
            used.by_source.iter().map(|(source, count)| format!("{source} {count}")).collect();
        if used.refused_count > 0 {
            how.push(format!("{} refused", used.refused_count));
        }
        [used.count.to_string(), used.action.clone(), how.join(", ")]
    });
    section("Actions", "action", rows, top)
}

fn unused(summary: &Summary) -> String {
    if summary.unused_actions.is_empty() {
        return String::new();
    }
    let mut lines = vec![format!("Actions with no record ({})", summary.unused_actions.len())];
    let mut line = String::new();
    for name in summary.unused_actions.iter().filter_map(|action| action.strip_prefix("core.")) {
        if line.len() + name.len() + 2 > LINE_WIDTH {
            lines.push(std::mem::take(&mut line) + ",");
        }
        line += if line.is_empty() { "  " } else { ", " };
        line += name;
    }
    lines.push(line);
    lines.push(
        "  The mouse's back and forward buttons, and chords a text box handles, leave none."
            .to_string(),
    );
    lines.join("\n")
}

fn commands(summary: &Summary, top: usize) -> String {
    let rows = summary.commands.iter().map(|used| {
        let mut said = callers(&used.callers);
        if used.failed_count > 0 {
            let _ = write!(said, ", {} failed", share(used.failed_count, used.count));
        }
        [used.count.to_string(), used.command.clone(), said]
    });
    let total = callers(&summary.callers);
    section(&format!("Commands: {total}"), "cli", rows, top)
}

fn callers(callers: &Callers) -> String {
    let said: Vec<String> = [
        (callers.agent_count, "by agents"),
        (callers.human_count, "by you"),
        (callers.unknown_count, "outside a pane"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, whose)| format!("{count} {whose}"))
    .collect();
    if said.is_empty() { "none".to_string() } else { said.join(", ") }
}

fn features(summary: &Summary, top: usize) -> String {
    let rows = summary.features.iter().map(|used| {
        let kind = match used.kind {
            FeatureKind::PaneEvent => "what happened to panes",
            FeatureKind::PaneType => "panes made, by type",
            FeatureKind::CommandGroup => "zeno commands",
            FeatureKind::Plugin => "plugin",
        };
        [used.count.to_string(), used.name.clone(), kind.to_string()]
    });
    section("Features", "feature", rows, top)
}

fn failures(summary: &Summary, top: usize) -> String {
    let failed = summary.failures.iter().map(|failure| {
        [failure.count.to_string(), failure.subsystem.clone(), failure.code.clone()]
    });
    let mut worst: Vec<_> = summary.commands.iter().filter(|used| used.failed_count > 0).collect();
    worst.sort_by(|one, other| {
        // Compared as fractions, so that no rate is rounded into a tie.
        (other.failed_count * one.count).cmp(&(one.failed_count * other.count))
    });
    let commands = worst.into_iter().map(|used| {
        let mut said = format!("{} of {}", share(used.failed_count, used.count), used.count);
        if used.usage_error_count > 0 {
            let _ = write!(said, ", {} not understood", used.usage_error_count);
        }
        [used.failed_count.to_string(), format!("zeno {}", used.command), said]
    });
    let parts = [
        section("Failures", "failure", failed, top),
        section("Commands that failed", "failure", commands, top),
    ];
    let parts: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join("\n\n")
}

fn harnesses(summary: &Summary, top: usize) -> String {
    let rows = summary.harnesses.iter().map(|used| {
        let count = used.command_count.to_string();
        let Some(name) = used.harness.clone() else {
            let said = "commands by agents, in no pane a harness was seen in";
            return [count, "(not known)".to_string(), said.to_string()];
        };
        [count, name, format!("commands, seen in {}", counted(used.pane_count as u64, "pane"))]
    });
    section("Harnesses", "harness", rows, top)
}

fn snapshots(summary: &Summary) -> String {
    if summary.snapshots.is_empty() {
        return String::new();
    }
    let mut lines = vec!["Setup, as last recorded".to_string()];
    for held in &summary.snapshots {
        let role = match held.role {
            Role::App => "app",
            Role::Daemon => "daemon",
            Role::Cli => "cli",
        };
        let version = held
            .config
            .zeno_version
            .as_ref()
            .map(|version| format!(" {version}"))
            .unwrap_or_default();
        lines.push(format!("  {role}{version} on {}, {}", held.machine, date(held.ts_ms)));
        let setup = serde_json::to_value(&held.config.setup).unwrap_or_default();
        for (name, value) in setup.as_object().into_iter().flatten() {
            lines.push(format!("    {name}: {}", plain(value)));
        }
    }
    lines.join("\n")
}

fn plain(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) if items.is_empty() => "none".to_string(),
        serde_json::Value::Array(items) => items.iter().map(plain).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

/// A title over rows of a count, a name and a remark, with the counts and the remarks lined up.
/// Nothing when there are no rows.
fn section(
    title: &str,
    by: &str,
    rows: impl ExactSizeIterator<Item = [String; 3]>,
    top: usize,
) -> String {
    let left_out = rows.len().saturating_sub(top);
    let rows: Vec<[String; 3]> = rows.take(top).collect();
    if rows.is_empty() {
        return String::new();
    }
    let width = |column: usize| rows.iter().map(|row| row[column].width()).max().unwrap_or(0);
    let (counts, names) = (width(0), width(1));
    let mut lines = vec![title.to_string()];
    for [count, name, remark] in &rows {
        lines.push(format!("  {count:>counts$}  {name:<names$}  {remark}").trim_end().to_string());
    }
    if left_out > 0 {
        lines.push(format!("  and {left_out} more: --by {by}"));
    }
    lines.join("\n")
}

/// What `sync` copied, a line for each machine.
pub(super) fn synced(machines: &[TelemetrySyncedMachine]) -> String {
    if machines.is_empty() {
        return "Zeno is set up to reach no SSH machine, so there was nothing to copy.".to_string();
    }
    let line = |synced: &TelemetrySyncedMachine| {
        let mut line = synced.daemon_id.clone();
        if !synced.machine.is_empty() {
            let _ = write!(line, " ({})", synced.machine);
        }
        let copied = match synced.events {
            0 => String::new(),
            events => format!("{}, {}", counted(events.into(), "record"), size(synced.bytes)),
        };
        let said = match (copied.is_empty(), synced.problem.is_empty()) {
            (true, true) => "nothing new".to_string(),
            (true, false) => synced.problem.clone(),
            (false, true) => copied,
            (false, false) => format!("{copied}. {}", synced.problem),
        };
        format!("{line}: {said}")
    };
    machines.iter().map(line).collect::<Vec<_>>().join("\n")
}

fn counted(count: u64, what: &str) -> String {
    if count == 1 { format!("1 {what}") } else { format!("{count} {what}s") }
}

/// A part of a whole, in percent. Never 0% or 100% for one that only rounds to it.
fn share(part: u64, whole: u64) -> String {
    match part * 100 / whole.max(1) {
        0 if part > 0 => "under 1%".to_string(),
        percent => format!("{percent}%"),
    }
}

fn size(bytes: u64) -> String {
    let tenths = bytes / 100_000;
    if tenths == 0 {
        return format!("{} kB", bytes.div_ceil(1000));
    }
    format!("{}.{} MB", tenths / 10, tenths % 10)
}

fn date(ts_ms: u64) -> String {
    format_date(i64::try_from(ts_ms).unwrap_or(i64::MAX))
}
