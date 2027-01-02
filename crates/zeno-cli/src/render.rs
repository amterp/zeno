//! What a window's answer looks like, for a person and for a program.
//!
//! Two renderings of one answer, and neither is the schema. The messages are the contract between
//! the app and this CLI; how they read is this CLI's own decision, which is why `--json` is a
//! reshaping rather than a dump - a program wants one flat list of panes it can filter, and the
//! wire shape nests them under daemons and tabs because that is how a window is built.
//!
//! Colour is written unconditionally and stripped on the way out. `main` wraps stdout in an
//! [`anstream`] stream, which keeps the escapes when a person is looking and removes them when the
//! output is a pipe or a file, or when `NO_COLOR` is set - so nothing here has to know which it is,
//! and no agent reading a pipe ever sees an escape in the middle of a pane name.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anstyle::{AnsiColor, Style};
use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;
use zeno_adapters::install::shell_word;
use zeno_core::AgentState;
use zeno_proto::{Response, Window, response};

use crate::Trouble;
use crate::diagram::{self, Lines};

/// How a refusal is marked, here so that `report` and this file agree on it.
pub const ERROR: Style = Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Red))).bold();

pub(crate) const NAME: Style = Style::new().bold();
pub(crate) const QUIET: Style = Style::new().dimmed();
const PLAIN: Style = Style::new();

/// What was typed, so whoever restarted an agent sees the command it came back with, and can
/// type it again by hand if the agent does not come back.
fn restarted_answer(restarted: &zeno_proto::Restarted, json: bool) -> String {
    if json {
        return json!({
            "pane": restarted.pane_id,
            "program": restarted.program,
            "killed": restarted.killed,
            "typed": restarted.typed,
        })
        .to_string();
    }
    let ended = if restarted.killed {
        format!("killed {}, which had not ended when asked to,", restarted.program)
    } else {
        format!("ended {}", restarted.program)
    };
    format!("{}  {ended} and typed: {}", restarted.pane_id, restarted.typed)
}

/// Its callsign alone, as `pane new` prints a pane it made, for the same reason: what a script does
/// next is name it. What came back without it is in `--json`.
fn reopened_answer(reopened: &zeno_proto::Reopened, json: bool) -> String {
    if !json {
        return reopened.callsign.clone();
    }
    let said = |text: &String| Some(text.clone()).filter(|text| !text.is_empty());
    json!({
        "pane": reopened.pane_id,
        "callsign": reopened.callsign,
        "resumed": reopened.resumed,
        "callsign_taken": said(&reopened.callsign_taken),
        "name_taken": said(&reopened.name_taken),
    })
    .to_string()
}

/// A line for each helper handed over, and for each that was the parent's already.
fn adopted_answer(adopted: &zeno_proto::Adopted, json: bool) -> String {
    let parent = &adopted.parent;
    if json {
        return json!({
            "parent": parent,
            "adopted": adopted.helpers,
            "already": adopted.already,
        })
        .to_string();
    }
    let handed =
        adopted.helpers.iter().map(|helper| format!("{helper} is now a helper of {parent}"));
    let already =
        adopted.already.iter().map(|helper| format!("{helper} was a helper of {parent} already"));
    handed.chain(already).collect::<Vec<_>>().join("\n")
}

/// The compaction thresholds applying to a pane, as `compact_at` and `nudge_at`, each
/// `{"percent", "source", "from"}`, and `compact_at_tokens` and `nudge_at_tokens`, each
/// `{"tokens", "source", "from"}`; null from a daemon that says none. The nudge's also says why
/// none is sent, when none is.
fn thresholds_json(thresholds: &zeno_proto::PaneThresholds) -> Value {
    let said = |threshold: &zeno_proto::PaneThreshold, unit: &str, value: Value| {
        json!({
            unit: value,
            "source": threshold.source,
            "from": Some(&threshold.from).filter(|from| !from.is_empty()),
        })
    };
    let threshold = |threshold: Option<&zeno_proto::PaneThreshold>| {
        threshold
            .map_or(Value::Null, |threshold| said(threshold, "percent", json!(threshold.percent)))
    };
    let tokens = |threshold: Option<&zeno_proto::PaneThreshold>| {
        threshold
            .map_or(Value::Null, |threshold| said(threshold, "tokens", json!(threshold.tokens)))
    };
    let mut nudge = threshold(thresholds.compact_nudge_at.as_ref());
    let mut nudge_tokens = tokens(thresholds.compact_nudge_at_tokens.as_ref());
    if !thresholds.nudge_withheld.is_empty() {
        let set = [
            (&mut nudge, thresholds.compact_nudge_at.as_ref().and_then(|at| at.percent).is_some()),
            (
                &mut nudge_tokens,
                thresholds.compact_nudge_at_tokens.as_ref().and_then(|at| at.tokens).is_some(),
            ),
        ];
        for (said, set) in set {
            if let Value::Object(said) = said
                && set
            {
                said.insert("withheld".to_string(), json!(thresholds.nudge_withheld));
            }
        }
    }
    json!({
        "compact_at": threshold(thresholds.compact_at.as_ref()),
        "nudge_at": nudge,
        "compact_at_tokens": tokens(thresholds.compact_at_tokens.as_ref()),
        "nudge_at_tokens": nudge_tokens,
    })
}

fn canvas_scrolled(at: &zeno_proto::CanvasScrolled, json: bool) -> String {
    if json {
        json!({
            "y_css_px": at.y_css_px,
            "height_css_px": at.height_css_px,
            "visible_css_px": at.visible_css_px,
        })
        .to_string()
    } else {
        format!("{:.0} of {:.0} px", at.y_css_px, at.height_css_px)
    }
}

/// The menu a click opened, an item to a line, or nothing: a click that opened none is best
/// judged from a screenshot.
fn input_given(given: &zeno_proto::InputGiven, json: bool) -> String {
    if json {
        let menu = given.menu.iter().map(|item| {
            json!({
                "title": item.title,
                "enabled": item.enabled,
                "checked": item.checked,
                "submenu": item.has_submenu,
            })
        });
        return json!({ "took": given.took, "menu": menu.collect::<Vec<_>>() }).to_string();
    }
    let lines = given.menu.iter().map(|item| {
        let checked = if item.checked { "✓ " } else { "" };
        let submenu = if item.has_submenu { " >" } else { "" };
        let dimmed = if item.enabled { "" } else { "  (dimmed)" };
        format!("{checked}{}{submenu}{dimmed}", item.title)
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// What `pane compaction` says of a pane when it sets nothing: a line for each threshold, with
/// what decided it, and one for each threshold in tokens that anything sets.
fn pane_thresholds(thresholds: &zeno_proto::PaneThresholds, json: bool) -> String {
    if json {
        return thresholds_json(thresholds).to_string();
    }
    let (Some(compact_at), Some(nudge_at)) =
        (thresholds.compact_at.as_ref(), thresholds.compact_nudge_at.as_ref())
    else {
        return "this pane's daemon is from before Zeno 0.25 and says nothing of thresholds. \
                Update Zeno on its machine to set them by harness, directory and pane."
            .to_string();
    };
    let line = |verb: &str, threshold: &zeno_proto::PaneThreshold| {
        let at = match (threshold.percent, threshold.tokens) {
            (Some(percent), _) => format!("{verb} at {percent}%"),
            (None, Some(tokens)) => format!("{verb} at {tokens} tokens"),
            (None, None) => format!("{verb}: off"),
        };
        let from = match threshold.source.as_str() {
            "pane" => "set for this pane".to_string(),
            "directory" => format!("from the config file's [[directory]] {}", threshold.from),
            "harness" => format!("from the config file's [harness.{}]", threshold.from),
            "root" => "from the config file's [plugins.compaction]".to_string(),
            _ => "nothing sets it".to_string(),
        };
        format!("{at}, {from}")
    };
    // A withheld nudge is withheld at each of its keys that is set, so the reason goes on each of
    // those lines, citing the compaction threshold in that line's unit.
    let withheld = |nudge_set: bool, compacted_at: Option<String>| {
        if !nudge_set {
            return String::new();
        }
        match (thresholds.nudge_withheld.as_str(), compacted_at) {
            ("at_or_above_compact_at", Some(at)) => {
                format!(
                    "; never sent, because this pane is compacted at {at}, which is not above it"
                )
            }
            ("at_or_above_compact_at", None) => {
                "; never sent, because this pane is compacted at or below each of its thresholds"
                    .to_string()
            }
            ("harness_cannot_compact", _) => {
                "; never sent, because its agent's harness gives Zeno no way to compact it"
                    .to_string()
            }
            _ => String::new(),
        }
    };
    let compact_tokens = thresholds.compact_at_tokens.as_ref().and_then(|at| at.tokens);
    let mut said = format!(
        "{}\n{}{}",
        line("compact", compact_at),
        line("nudge", nudge_at),
        withheld(
            nudge_at.percent.is_some(),
            compact_at.percent.map(|percent| format!("{percent}%"))
        ),
    );
    let token_lines = [
        ("compact", &thresholds.compact_at_tokens, None),
        ("nudge", &thresholds.compact_nudge_at_tokens, Some(compact_tokens)),
    ];
    for (verb, threshold, nudging) in token_lines {
        if let Some(threshold) = threshold.as_ref().filter(|threshold| threshold.source != "unset")
        {
            said.push('\n');
            let verb = if threshold.tokens.is_some() { verb } else { &format!("{verb} in tokens") };
            said.push_str(&line(verb, threshold));
            if let Some(compact_tokens) = nudging {
                said.push_str(&withheld(
                    threshold.tokens.is_some(),
                    compact_tokens.map(|tokens| format!("{tokens} tokens")),
                ));
            }
        }
    }
    said
}

/// The closed panes that can be reopened, newest first: a row each, with its callsign first since
/// that is what `--pane` takes, then its name, what it ran, where, and for how much longer. A
/// helper that closed with its parent says so, since a reopen naming no pane passes over it while
/// a pane somebody closed is remembered.
fn closed_panes(closed: &zeno_proto::ClosedPanes, now_ms: i64, json: bool) -> String {
    let ms = |ms: u64| i64::try_from(ms).unwrap_or(i64::MAX);
    if json {
        let said = |text: &String| Some(text.clone()).filter(|text| !text.is_empty());
        let listed: Vec<Value> = closed
            .panes
            .iter()
            .map(|pane| {
                json!({
                    "pane": pane.pane_id,
                    "daemon": said(&pane.daemon_id),
                    "callsign": pane.callsign,
                    "label": said(&pane.label),
                    "cwd": pane.cwd,
                    "agent": said(&pane.agent),
                    "resumes": pane.resumes,
                    "parent": said(&pane.parent_callsign),
                    "closed_with_parent": pane.closed_with_parent,
                    "closed_at": since_json(ms(pane.closed_at_ms)),
                    "until": since_json(ms(pane.until_ms)),
                })
            })
            .collect();
        return json!({ "closed": listed }).to_string();
    }
    if closed.panes.is_empty() {
        return styled("no closed pane can be reopened", QUIET);
    }
    closed
        .panes
        .iter()
        .map(|pane| {
            let ran = if pane.conversation_group.is_empty() {
                match (pane.agent.as_str(), pane.resumes) {
                    // A plain shell or a canvas: the daemon does not say which it was.
                    ("", _) => "no agent".to_string(),
                    (agent, true) => format!("{agent}, resumed"),
                    (agent, false) => format!("{agent}, as a shell"),
                }
            } else {
                format!("Conversation, {}", pane.conversation_group)
            };
            let name =
                if pane.label.is_empty() { String::new() } else { format!("{}  ", pane.label) };
            let closed_ago = held_for(ms(pane.closed_at_ms), now_ms);
            let left = held_for(now_ms, ms(pane.until_ms));
            let with = match (pane.closed_with_parent, pane.parent_callsign.as_str()) {
                (false, _) => String::new(),
                (true, "") => " with its parent".to_string(),
                (true, parent) => format!(" with {parent}"),
            };
            let when = styled(&format!("closed{with} {closed_ago} ago, {left} left"), QUIET);
            format!("{}  {name}{ran}  {}  {when}", pane.callsign, pane.cwd)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What only the machine the CLI runs on can say about a window it is describing: the CLI reads
/// this machine's files, and a window may hold panes on others. The default says nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Local {
    /// The socket of the daemon this CLI is on, which names the one machine in a window's answer
    /// the rest of this describes.
    pub daemon_socket: Option<String>,
    pub stale_adapter_copies: Vec<crate::harness::copies::Stale>,
    /// The plugins each daemon, by its socket, reported failed, stopped or degraded.
    pub troubled_plugins: BTreeMap<String, Vec<TroubledPlugin>>,
    pub daemons_without_scoped_compaction: BTreeSet<String>,
    /// The app macOS charges each daemon's panes to, by the daemon's socket, where it is gone.
    pub gone_apps: BTreeMap<String, PathBuf>,
}

/// A plugin a daemon reported not doing all of its work (`docs/lua-plugins.md`, section 7.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TroubledPlugin {
    pub name: String,
    /// `failed`, `stopped` or `degraded`.
    pub health: String,
    pub problem: String,
    pub built_in: bool,
}

impl Local {
    fn stale_copies_on(&self, machine: &zeno_proto::Machine) -> &[crate::harness::copies::Stale] {
        if self.daemon_socket.as_deref() == Some(machine.socket.as_str()) {
            &self.stale_adapter_copies
        } else {
            &[]
        }
    }
}

/// Turns an answer into what should be printed, or into the reason there is nothing to print.
pub fn answer(response: &Response, json: bool) -> Result<String, Trouble> {
    answer_on(response, json, &Local::default())
}

/// A JSON answer, with the window's note to the author beside it when there is one.
fn noted(mut answer: Value, note: &str) -> String {
    if !note.is_empty() {
        answer["note"] = json!(note);
    }
    answer.to_string()
}

/// [`answer`], for a CLI that knows what is true of the machine it is on.
#[allow(clippy::too_many_lines)]
pub fn answer_on(response: &Response, json: bool, local: &Local) -> Result<String, Trouble> {
    match &response.payload {
        Some(response::Payload::Failure(failure)) => Err(Trouble::Refused(failure.reason.clone())),
        // The same exit as a window that took the request and never answered, one hop further
        // in: the window's daemon took it and never answered, so a retry may repeat it.
        Some(response::Payload::Unanswered(unanswered)) if !unanswered.pane_id.is_empty() => {
            Err(Trouble::MayHaveMade {
                reason: unanswered.reason.clone(),
                pane: unanswered.pane_id.clone(),
            })
        }
        Some(response::Payload::Unanswered(unanswered)) => {
            Err(Trouble::Unanswered(unanswered.reason.clone()))
        }
        Some(response::Payload::Ok(ok)) if !ok.note.is_empty() => Ok(if json {
            json!({ "ok": true, "note": ok.note }).to_string()
        } else {
            ok.note.clone()
        }),
        Some(response::Payload::Ok(_)) => {
            // Nothing to say. Silence is the answer to a request that did what it was asked, and
            // JSON gets an object anyway so that `--json` always produces one.
            Ok(if json { json!({ "ok": true }).to_string() } else { String::new() })
        }
        Some(response::Payload::Made(made)) => Ok(if json {
            let callsign = Some(&made.callsign).filter(|callsign| !callsign.is_empty());
            noted(json!({ "pane": made.pane_id, "callsign": callsign }), &made.note)
        } else {
            // The callsign alone, with nothing around it, because the next line of a script, or
            // an agent's next message, is `zeno pane send --pane "$(zeno pane new --down)"`.
            // The id from a daemon that draws none.
            if made.callsign.is_empty() { made.pane_id.clone() } else { made.callsign.clone() }
        }),
        // The pane it went to, as `Made` prints one. Nothing when nothing was asking, which is no
        // failure: `[ -n "$(zeno focus --asking)" ]` is how a script asks whether it went.
        Some(response::Payload::Asking(went)) => Ok(match (json, went.pane_id.is_empty()) {
            (true, true) => json!({ "pane": null }).to_string(),
            (true, false) => json!({ "pane": went.pane_id, "daemon": went.daemon_id }).to_string(),
            (false, _) => went.pane_id.clone(),
        }),
        // The same shape as `Asking`: the pane, or nothing at either end of the history.
        Some(response::Payload::Went(went)) => Ok(match (json, went.pane_id.is_empty()) {
            (true, true) => json!({ "pane": null }).to_string(),
            (true, false) => json!({ "pane": went.pane_id, "daemon": went.daemon_id }).to_string(),
            (false, _) => went.pane_id.clone(),
        }),
        Some(response::Payload::Window(window)) => Ok(if json {
            window_json(window, Others::All, local).to_string()
        } else {
            window_text(window, now_ms(), Others::All, true, local)
        }),
        Some(response::Payload::PaneText(read)) => Ok(if json {
            json!({ "text": read.text, "rows": read.rows, "truncated": read.truncated }).to_string()
        } else {
            // Leave the text by itself so callers can pipe it to another command.
            read.text.clone()
        }),
        Some(response::Payload::PaneMatches(matches)) => Ok(if json {
            json!({ "rows": matches.rows, "alternate": matches.alternate }).to_string()
        } else {
            matches.rows.iter().map(u64::to_string).collect::<Vec<_>>().join("\n")
        }),
        Some(response::Payload::CanvasWritten(written)) => Ok(if json {
            noted(json!({ "revision": written.revision }), &written.note)
        } else {
            written.revision.to_string()
        }),
        Some(response::Payload::CanvasRead(read)) if json => canvas_metadata(read),
        Some(response::Payload::Daemons(daemons)) => Ok(if json {
            daemons_json(daemons, local).to_string()
        } else {
            daemons_text(daemons, local)
        }),
        // One line each, because a watch is read a line at a time as it arrives. The pane's name
        // first, so `grep --line-buffered p1w3r07bsd` is a filter.
        Some(response::Payload::PaneState(agent)) => Ok(pane_state_answer(agent, json)),
        Some(response::Payload::Restarted(restarted)) => Ok(restarted_answer(restarted, json)),
        Some(response::Payload::Reopened(reopened)) => Ok(reopened_answer(reopened, json)),
        Some(response::Payload::Adopted(adopted)) => Ok(adopted_answer(adopted, json)),
        Some(response::Payload::ClosedPanes(closed)) => Ok(closed_panes(closed, now_ms(), json)),
        Some(response::Payload::Opened(opened)) if !opened.pane_id.is_empty() => Ok(if json {
            json!({ "window": opened.window, "pane": opened.pane_id, "callsign": opened.callsign })
                .to_string()
        } else if opened.callsign.is_empty() {
            opened.pane_id.clone()
        } else {
            opened.callsign.clone()
        }),
        Some(response::Payload::Opened(opened)) => Ok(if json {
            json!({ "window": opened.window }).to_string()
        } else {
            opened.window.clone()
        }),
        Some(response::Payload::CanvasScrolled(at)) => Ok(canvas_scrolled(at, json)),
        Some(response::Payload::InputGiven(given)) => Ok(input_given(given, json)),
        Some(response::Payload::PaneThresholds(thresholds)) => {
            Ok(pane_thresholds(thresholds, json))
        }
        Some(response::Payload::PaneClosed(closed)) => Ok(if json {
            json!({ "pane": closed.pane_id, "daemon": closed.daemon_id, "closed": true })
                .to_string()
        } else {
            format!("{}  {}", closed.pane_id, styled("closed", QUIET))
        }),
        // A daemon on a watch, which says whether the lines about its panes can be believed. The
        // same keys as `daemons[]` in `zeno window --json`, and no `pane`, which is how a reader
        // tells it from a pane's line.
        Some(response::Payload::BackendHealth(health)) => Ok(if json {
            json!({ "daemon": health.daemon_id, "state": health.state, "detail": health.detail })
                .to_string()
        } else {
            format!("{}  {}", health.daemon_id, styled(&health.state, health_style(&health.state)))
        }),
        Some(other) => Err(Trouble::Refused(format!(
            "the window answered with {}, which nothing here asked for. That is a bug in zeno \
             rather than anything to do with the request.",
            named(other)
        ))),
        None => Err(Trouble::Refused(
            "the window answered with an empty message. That is a bug in zeno: every request \
             has an answer, even a refusal."
                .to_string(),
        )),
    }
}

fn canvas_metadata(read: &zeno_proto::CanvasRead) -> Result<String, Trouble> {
    let document = read
        .document
        .as_ref()
        .ok_or_else(|| Trouble::Refused("the window returned an empty canvas answer".into()))?;
    let mut metadata = json!({
        "kind": canvas_kind(document.kind()),
        "title": document.title,
        "revision": read.revision,
    });
    if document.kind() == zeno_proto::CanvasKind::Image {
        metadata["image_type"] = json!(document.image_type);
    }
    if !document.machine.is_empty() {
        metadata["machine"] = json!(document.machine);
    }
    if document.kind() == zeno_proto::CanvasKind::Html {
        // `null` until a window has drawn this revision's page and said how its scripts went.
        metadata["script_errors"] = json!(
            read.script_errors
                .as_ref()
                .map(|reported| { reported.errors.iter().map(script_error).collect::<Vec<_>>() })
        );
        if read.script_errors.as_ref().is_some_and(|reported| reported.truncated) {
            metadata["script_errors_truncated"] = json!(true);
        }
    }
    Ok(metadata.to_string())
}

fn script_error(error: &zeno_proto::CanvasScriptError) -> Value {
    use zeno_proto::canvas_script_error::Kind;
    json!({
        "kind": match error.kind() {
            Kind::Parse => "parse",
            Kind::Exception => "exception",
            Kind::Rejection => "rejection",
            Kind::Load => "load",
            Kind::Unspecified => "unknown",
        },
        "message": error.message,
        "line": error.line,
        "column": error.column,
        "source": error.source,
    })
}

fn canvas_kind(kind: zeno_proto::CanvasKind) -> &'static str {
    match kind {
        zeno_proto::CanvasKind::Markdown => "markdown",
        zeno_proto::CanvasKind::Html => "html",
        zeno_proto::CanvasKind::Image => "image",
        zeno_proto::CanvasKind::Url => "url",
        zeno_proto::CanvasKind::Unspecified => "unknown",
    }
}

fn pane_state<'a>(
    pane: Option<&zeno_proto::RosterPane>,
    agent: Option<&'a zeno_proto::PaneStateChanged>,
) -> &'a str {
    match pane {
        _ if agent.is_some_and(|agent| agent.state == "unreachable") => "unreachable",
        _ if agent.is_some_and(|agent| agent.asks.is_some()) => "blocked",
        Some(pane) if pane.conversation().is_some() => "conversation",
        Some(pane) if pane.canvas().is_some() => "canvas",
        Some(pane) if matches!(pane.kind, Some(zeno_proto::roster_pane::Kind::Rows(_))) => "rows",
        Some(pane) if pane.kind.is_none() => "unknown",
        _ => agent.map_or("unknown", display_state),
    }
}

fn display_state(agent: &zeno_proto::PaneStateChanged) -> &str {
    displayed_program(agent).map_or(&agent.state, |report| report.state().as_str())
}

fn displayed_program(agent: &zeno_proto::PaneStateChanged) -> Option<&zeno_proto::ProgramStatus> {
    let statuses = agent.program_status.as_ref()?;
    let id = statuses.display_id.as_ref()?;
    statuses.records.iter().find(|report| &report.id == id)
}

/// Who reported `record`. A window before command tracking sends none, and meant OSC 7501.
fn program_source(record: &zeno_proto::ProgramStatus) -> &str {
    if record.source.is_empty() { "osc7501" } else { &record.source }
}

fn display_since_ms(agent: &zeno_proto::PaneStateChanged) -> i64 {
    displayed_program(agent)
        .map_or(agent.state_since_ms, |report| i64::try_from(report.since_ms).unwrap_or(i64::MAX))
}

fn pane_state_answer(agent: &zeno_proto::PaneStateChanged, json: bool) -> String {
    if json {
        let mut value = json!({
            "pane": agent.pane_id,
            "daemon": agent.daemon_id,
            "state": agent.state,
            "state_since_ms": observed_ms(agent.state_since_ms),
        });
        if let Some(covered) = &agent.prompt_covered_by {
            value["prompt_covered_by"] = covered.clone().into();
        }
        if agent.asks.is_some() {
            value["asks"] = asks_json(agent);
        }
        // Left out rather than empty: an empty string is not something to call a pane.
        if !agent.label.is_empty() {
            value["label"] = agent.label.clone().into();
        }
        value.to_string()
    } else {
        // The label last, since it is the one field that can hold a space.
        let state = styled(&agent.state, agent_style(&agent.state));
        let covered = agent
            .prompt_covered_by
            .as_ref()
            .map(|description| format!("  (prompt covered by {description})"))
            .unwrap_or_default();
        let asks = asks_words(agent).map(|words| format!("  ({words})")).unwrap_or_default();
        format!("{}  {state}{asks}{covered}  {}", agent.pane_id, agent.label).trim_end().to_string()
    }
}

/// Why a pane whose type asks the person reads blocked.
fn asks_words(agent: &zeno_proto::PaneStateChanged) -> Option<String> {
    agent.asks.as_ref().map(|asks| format!("{} asks: {}", asks.r#type, asks.title))
}

fn asks_json(agent: &zeno_proto::PaneStateChanged) -> Value {
    agent.asks.as_ref().map_or(
        Value::Null,
        |asks| json!({ "type": asks.r#type, "title": asks.title, "agent_state": asks.agent_state }),
    )
}

/// What this machine's daemon holds, answered in a window's place when no window did.
///
/// A window's answer with what only a window has left out - places, the keyboard, what is on
/// screen - and headed with which daemon answered, so nobody reads it as a window's.
/// `answered_by` in the JSON says the same, and a window's own answer never carries it.
pub fn daemon_window(window: &Window, socket: &str, json: bool, local: &Local) -> String {
    if json {
        let mut answer = window_json(window, Others::None, local);
        if let Value::Object(fields) = &mut answer {
            fields.insert("answered_by".to_string(), json!("daemon"));
            fields.insert("name".to_string(), Value::Null);
        }
        return answer.to_string();
    }
    let heading = styled(&format!("no window answered; the zeno-daemon at {socket} holds:"), QUIET);
    format!("{heading}\n{}", window_text(window, now_ms(), Others::None, false, local))
}

/// What a payload is called, for the one message that says a build disagrees with itself.
pub(crate) fn named(payload: &response::Payload) -> &'static str {
    match payload {
        response::Payload::Ok(_) => "an ok",
        response::Payload::Failure(_) => "a refusal",
        response::Payload::Attached(_) => "an attached pane",
        response::Payload::Bindings(_) => "a list of key bindings",
        response::Payload::Appearance(_) => "an appearance",
        response::Payload::TerminalLinkPreview(_) => "a terminal link preview",
        response::Payload::TerminalLinkUrl(_) => "the terminal link's expanded URL",
        response::Payload::Window(_) => "a window",
        response::Payload::Made(_) => "a pane",
        response::Payload::WindowFrame(_) => "a window frame",
        response::Payload::PaneText(_) => "a pane's text",
        response::Payload::PaneMatches(_) => "a pane's search results",
        response::Payload::Daemons(_) => "a list of daemons",
        response::Payload::PaneState(_) => "a pane's state",
        response::Payload::PaneThresholds(_) => "a pane's compaction thresholds",
        response::Payload::PaneClosed(_) => "a closed pane",
        response::Payload::Unanswered(_) => "a request nobody answered",
        response::Payload::BackendHealth(_) => "a daemon's health",
        response::Payload::KeyHandled(_) => "a keystroke's outcome",
        response::Payload::Asking(_) => "the pane that asked",
        response::Payload::Went(_) => "where the focus history went",
        response::Payload::Opened(_) => "a window opened",
        response::Payload::Reopening(_) => "the windows to reopen",
        response::Payload::AppClaim(_) => "a claim on the app",
        response::Payload::LayoutMoved(_) => "word that the layout may have moved",
        response::Payload::Restarted(_) => "an agent restarted",
        response::Payload::Draft(_) => "a message box's draft",
        response::Payload::Reopened(_) => "a pane reopened",
        response::Payload::ClosedPanes(_) => "the closed panes that can be reopened",
        response::Payload::ImagePasteTarget(_) => "an image paste destination",
        response::Payload::ImagePastePrepared(_) => "a prepared image paste",
        response::Payload::CanvasWritten(_) => "a canvas write",
        response::Payload::CanvasRead(_) => "a canvas document",
        response::Payload::CanvasScreenshot(_) => "a canvas screenshot",
        response::Payload::WindowScreenshot(_) => "a window screenshot",
        response::Payload::CanvasScrolled(_) => "where a canvas's page is",
        response::Payload::InputGiven(_) => "what came of input",
        response::Payload::CanvasRendered(_) => "a rendered canvas",
        response::Payload::CanvasBridgePosted(_) => "where a canvas's post was kept",
        response::Payload::CanvasForwarding(_) => "where a URL canvas loads its page from",
        response::Payload::CanvasKeyHandled(_) => "a canvas key's outcome",
        response::Payload::KeypadEnterRead(_) => "what the keypad's Enter stands for",
        response::Payload::CopyModeResult(_) => "a copy-mode step's outcome",
        response::Payload::KeyboardMoves(_) => "how often the keyboard was moved by hand",
        response::Payload::FocusWaits(_) => "a pane a focus would wait on its daemon to reach",
        response::Payload::UpgradeCommand(_) => "an upgrade command",
        response::Payload::OverlayLayout(_) => "where a window's overlays go",
        response::Payload::OmniBarResults(_) => "omni bar results",
        response::Payload::ContextMenuActions(_) => "the plugin actions for a context menu",
        response::Payload::PaneCapture(_) => "a pane's screen captured",
        response::Payload::PanePortOpened(_) => "an opened port",
        response::Payload::PaneLinkOpening(_) => "whether a link is being forwarded",
        response::Payload::Actions(_) => "the action catalog",
        response::Payload::PluginPrompt(_) => "a plugin's question",
        response::Payload::PluginPromptMatches(_) => "the options of a plugin's question",
        response::Payload::PluginAnswerUndelivered(_) => "an answer a plugin never got",
        response::Payload::TelemetrySynced(_) => "usage records copied",
        response::Payload::Adopted(_) => "helpers handed to another pane",
        response::Payload::LuaRan(_) => "what a Lua script ran to",
        response::Payload::LuaWatched(_) => "an ephemeral plugin loaded",
    }
}

/// Every window under this home, one row each: the open ones, or with `closed` the closed ones.
///
/// A summary rather than each window's whole answer: what somebody running this wants is which
/// window is which, and the name to reach it by. Every window of an app answers on one socket, so
/// each answer is the window that answered and the others it describes. More than one answer is
/// more than one app - two installs, or a development build beside the release - and each row
/// then says which socket reaches it.
pub fn windows(
    answers: &[(String, Result<Response, Trouble>)],
    here: Option<&str>,
    closed: bool,
    json: bool,
) -> String {
    let rows = window_rows(answers, here, closed);
    if json {
        let listed: Vec<Value> = rows
            .iter()
            .map(|row| match &row.unreadable {
                // Listed with its reason rather than dropped: an app that is there and will not
                // answer is the case somebody running this is looking for.
                Some(detail) => json!({
                    "window": null,
                    "open": null,
                    "here": false,
                    "socket": row.socket,
                    "unreadable": detail,
                }),
                None => json!({
                    "window": row.name,
                    "open": !closed,
                    "here": row.here,
                    "socket": row.socket,
                    "panes": row.panes,
                    "tabs": row.tabs,
                    "keyboard": row.keyboard,
                }),
            })
            .collect();
        return json!({ "windows": listed }).to_string();
    }

    if answers.is_empty() {
        return styled("no Zeno window is listening", QUIET);
    }
    if rows.is_empty() {
        return styled(if closed { "no window is closed" } else { "no window is open" }, QUIET);
    }
    let apps = answers.len() > 1;
    let width = rows.iter().map(|row| row.name.chars().count()).max().unwrap_or(0);
    rows.iter()
        .map(|row| {
            if let Some(detail) = &row.unreadable {
                return format!("  {} {}", styled(&row.socket, NAME), styled(detail, QUIET));
            }
            let mark = if row.here { "▸" } else { " " };
            let panes = if row.panes == 1 { "pane" } else { "panes" };
            let tabs = if row.tabs == 1 { "tab" } else { "tabs" };
            let mut line = format!(
                "{mark} {}  {}",
                styled(&format!("{:width$}", row.name), NAME),
                styled(
                    &format!(
                        "{} {panes}, {} {tabs}{}",
                        row.panes,
                        row.tabs,
                        attention_said(row.needing_attention)
                    ),
                    QUIET
                )
            );
            if apps {
                line.push_str("  ");
                line.push_str(&styled(&row.socket, QUIET));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One row of `zeno window list`.
struct WindowRow {
    name: String,
    socket: String,
    here: bool,
    panes: usize,
    tabs: usize,
    /// Counted for a closed window alone, whose panes nobody is looking at.
    needing_attention: usize,
    /// The pane the keyboard is on, which only the window that answered can say.
    keyboard: Option<String>,
    unreadable: Option<String>,
}

fn window_rows(
    answers: &[(String, Result<Response, Trouble>)],
    here: Option<&str>,
    closed: bool,
) -> Vec<WindowRow> {
    let mut rows = Vec::new();
    for (socket, answer) in answers {
        let Ok(Some(response::Payload::Window(window))) =
            answer.as_ref().map(|response| response.payload.as_ref())
        else {
            let detail = match answer {
                Err(trouble) => trouble.detail().to_string(),
                Ok(_) => "the app answered with something else".to_string(),
            };
            rows.push(WindowRow {
                name: String::new(),
                socket: socket.clone(),
                here: false,
                panes: 0,
                tabs: 0,
                needing_attention: 0,
                keyboard: None,
                unreadable: Some(detail),
            });
            continue;
        };
        if !closed {
            rows.push(WindowRow {
                name: window.name.clone(),
                socket: socket.clone(),
                // The window that answered is the one a command here would reach: the window
                // holding this pane's tab, from inside one.
                here: here == Some(socket.as_str()),
                panes: counted_panes(window),
                tabs: counted_tabs(window),
                needing_attention: 0,
                keyboard: keyboard_pane(window),
                unreadable: None,
            });
        }
        let states = states(window);
        for other in window.windows.iter().filter(|other| is_closed(other) == closed) {
            rows.push(WindowRow {
                name: other.name.clone(),
                socket: socket.clone(),
                here: false,
                panes: held_panes(other).count(),
                tabs: other.tabs.len(),
                needing_attention: if closed { needing_attention(other, &states) } else { 0 },
                keyboard: None,
                unreadable: None,
            });
        }
    }
    rows
}

/// Every app's whole answer, one after another, when the caller narrowed to none of them.
///
/// Distinct from [`windows`] above, which is `window list` and is a summary: this is what
/// `zeno window` prints, asked of each app that answered. Every window of an app answers on one
/// socket, so more than one answer is more than one app - two installs, or two homes - and each
/// answer covers all of that app's windows. Headed by the window that answered, with the socket
/// beside it in both shapes, since that is what `--socket` takes and what the next command needs.
pub fn answers(
    answers: &[(String, Result<Response, Trouble>)],
    json: bool,
    local: &Local,
) -> String {
    if json {
        let listed: Vec<Value> = answers
            .iter()
            .map(|(path, answer)| {
                let mut row = json!({ "socket": path });
                match answer {
                    Ok(response) => match &response.payload {
                        Some(response::Payload::Window(window)) => {
                            // Flattened into the row rather than nested under a key, so that one
                            // window's answer is the same object here as it is on its own and a
                            // filter written for one reads across all of them:
                            // `.windows[].panes[] | select(.state == "blocked")`.
                            if let Value::Object(fields) = window_json(window, Others::All, local) {
                                for (key, value) in fields {
                                    row[key] = value;
                                }
                            }
                        }
                        // Any other answer, such as a pane's text or the daemons, as it would be
                        // answered alone, under `answer`.
                        _ => match answer_alone(response, true) {
                            Ok(text) => {
                                row["answer"] = serde_json::from_str(&text).unwrap_or(json!(text));
                            }
                            Err(detail) => row["unreadable"] = json!(detail),
                        },
                    },
                    Err(trouble) => row["unreadable"] = json!(trouble.detail()),
                }
                row
            })
            .collect();
        return json!({ "windows": listed }).to_string();
    }

    answers
        .iter()
        .map(|(path, answer)| {
            let name = match answer {
                Ok(Response { payload: Some(response::Payload::Window(window)) })
                    if !window.name.is_empty() =>
                {
                    window.name.clone()
                }
                _ => "a Zeno".to_string(),
            };
            let heading = format!("{} {}", styled(&name, NAME), styled(path, QUIET));
            let body = match answer {
                Ok(response) => match &response.payload {
                    Some(response::Payload::Window(window)) => {
                        window_text(window, now_ms(), Others::All, true, local)
                    }
                    _ => answer_alone(response, false)
                        .unwrap_or_else(|detail| styled(&detail, QUIET)),
                },
                Err(trouble) => styled(trouble.detail(), QUIET),
            };
            format!("{heading}\n{}", body.trim_end())
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// An answer as it is printed when one app gives it, or why it cannot be.
fn answer_alone(response: &Response, json: bool) -> Result<String, String> {
    answer(response, json).map_err(|trouble| trouble.detail().to_string())
}

fn counted_panes(window: &Window) -> usize {
    tabs(window).map(|tab| tab.panes.len()).sum()
}

fn counted_tabs(window: &Window) -> usize {
    tabs(window).count()
}

/// Every tab the window holds, in the order it walks them.
fn tabs(window: &Window) -> impl Iterator<Item = &zeno_proto::RosterTab> {
    window.roster.iter().flat_map(|roster| roster.tabs.iter())
}

/// The tabs no window shows, which hiding a pane makes.
fn hidden_tabs(window: &Window) -> impl Iterator<Item = &zeno_proto::RosterTab> {
    window.roster.iter().flat_map(|roster| roster.hidden.iter())
}

/// The panes floating over a window whichever tab it shows, from the back of their stack.
fn window_floating(window: &Window) -> &[zeno_proto::RosterPane] {
    window.roster.as_ref().map_or(&[], |roster| roster.window_floating.as_slice())
}

/// Which other windows a window's answer lists: all of them, only the open ones, or none for an
/// answer that has no windows to speak of, such as the daemon's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Others {
    All,
    Open,
    None,
}

impl Others {
    fn include(self, other: &zeno_proto::OtherWindow) -> bool {
        match self {
            Others::All => true,
            Others::Open => !is_closed(other),
            Others::None => false,
        }
    }
}

/// How another window is headed: by its name, which is what `zeno tab move --window` and
/// `--window` take, and whether it is closed.
fn other_heading(other: &zeno_proto::OtherWindow) -> String {
    if is_closed(other) { format!("{} (closed)", other.name) } else { other.name.clone() }
}

fn is_closed(other: &zeno_proto::OtherWindow) -> bool {
    other.pid == 0
}

/// The one line that stands for every closed window. They pile up for weeks, and a program reads
/// all of this each time it asks what is running.
fn closed_windows_line(
    window: &Window,
    states: &BTreeMap<&str, &zeno_proto::PaneStateChanged>,
) -> Option<String> {
    let closed: Vec<_> = window.windows.iter().filter(|other| is_closed(other)).collect();
    if closed.is_empty() {
        return None;
    }
    let panes: usize = closed.iter().map(|other| held_panes(other).count()).sum();
    let asking: usize = closed.iter().map(|other| needing_attention(other, states)).sum();
    let counted =
        |count: usize, one: &str| format!("{count} {one}{}", if count == 1 { "" } else { "s" });
    Some(format!(
        "{}, {}{}: zeno window list --closed",
        counted(closed.len(), "closed window"),
        counted(panes, "pane"),
        attention_said(asking),
    ))
}

fn held_panes(other: &zeno_proto::OtherWindow) -> impl Iterator<Item = &zeno_proto::RosterPane> {
    other.tabs.iter().flat_map(|tab| &tab.panes)
}

/// How many of a window's panes hold an agent that goes no further until somebody comes.
fn needing_attention(
    other: &zeno_proto::OtherWindow,
    states: &BTreeMap<&str, &zeno_proto::PaneStateChanged>,
) -> usize {
    held_panes(other)
        .filter_map(|pane| states.get(pane.pane_id.as_str()))
        .filter(|agent| matches!(agent.state.as_str(), "blocked" | "stuck" | "crashed"))
        .count()
}

fn attention_said(count: usize) -> String {
    match count {
        0 => String::new(),
        1 => ", 1 needs attention".to_string(),
        count => format!(", {count} need attention"),
    }
}

/// A window as somebody reads it: its tabs, the panes in them, then the machines behind them.
///
/// Tabs first because that is the window: it holds an ordered list of them and shows one, so a
/// person reading this is reading the thing they navigate. The machines follow rather than
/// heading the list, because a tab may hold panes on two of them and grouping by machine would
/// describe a window that no longer exists (MIP-2, Fencil: sidebar-machine-footer,
/// zeno-units-window-tab-pane).
///
/// Which machine holds a pane is on the pane's own row, and only while more than one is
/// attached. On one machine the answer is on every row and says nothing.
///
/// Closed windows are counted rather than listed, except in a drawing, whose caller asked for
/// every tab.
fn window_text(window: &Window, now_ms: i64, others: Others, drawn: bool, local: &Local) -> String {
    let keyboard = keyboard_pane(window);
    let states = states(window);
    let machines: Vec<&zeno_proto::Machine> = window.daemons.iter().collect();
    let say_machine = machines.len() > 1;
    let drawing = Drawing::of(window, keyboard.as_deref(), say_machine);
    let count_closed = others == Others::All && drawing.is_none();
    let others = if count_closed { Others::Open } else { others };
    let helpers = Helpers::of(window, others, drawing.as_ref());
    let widths = Widths::across(window, &states, now_ms, &helpers);
    let rows = Rows { widths: &widths, states: &states, now_ms, say_machine, helpers: &helpers };

    let mut lines: Vec<String> = Vec::new();
    for tab in tabs(window) {
        match drawing.as_ref().and_then(|drawing| drawing.layout(&tab.tab_id)) {
            Some(layout) => {
                lines.push(drawn_tab_line(&widths, tab, layout));
                if let Some(drawing) = &drawing {
                    lines.extend(drawing.tab(layout, tab, &states, terminal_width()));
                }
            }
            None => lines.extend(rows.tab(tab, keyboard.as_deref(), drawn, !tab.nested_helpers)),
        }
    }

    // The panes floating over this window whichever tab it shows, which no tab above lists.
    let floating = window_floating(window);
    if !floating.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(styled("floating over the window", NAME));
        for pane in floating {
            let has_keyboard = keyboard.as_deref() == Some(pane.pane_id.as_str());
            lines.push(rows.pane(pane, has_keyboard, drawn, 0));
        }
    }

    // Other windows' tabs, after this window's own. A tab belongs to exactly one window, so
    // these are not this window's to show - but any verb works from any window.
    for other in window.windows.iter().filter(|other| others.include(other)) {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(styled(&other_heading(other), NAME));
        for tab in &other.tabs {
            // Drawn when the answer laid it out, which a window does for every window's tabs; a
            // window too old to lay out another window's tabs has them listed.
            match drawing.as_ref().zip(drawing.as_ref().and_then(|d| d.layout(&tab.tab_id))) {
                Some((drawing, layout)) => {
                    lines.push(drawn_tab_line(&widths, tab, layout));
                    lines.extend(drawing.tab(layout, tab, &states, terminal_width()));
                }
                None => lines.extend(rows.tab(tab, None, drawn, !tab.nested_helpers)),
            }
        }
    }

    if let Some(line) = count_closed.then(|| closed_windows_line(window, &states)).flatten() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(styled(&line, NAME));
    }

    // Hidden panes, which no window shows, so no window's list above has them. Listed as another
    // window's are, without places or the keyboard. When every pane is listed under its parent,
    // keep the tab's heading only if it carries a color.
    let hidden: Vec<&zeno_proto::RosterTab> = hidden_tabs(window)
        .filter(|tab| !tab.color.is_empty() || tab.panes.iter().any(|pane| !helpers.moved(pane)))
        .collect();
    if !hidden.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(styled("hidden", NAME));
        for tab in hidden {
            lines.extend(rows.tab(tab, keyboard.as_deref(), drawn, false));
        }
    }

    if let Some(quick) = &window.quick_terminal {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        let visibility = if quick.visible { "shown" } else { "hidden" };
        lines.push(format!(
            "Quick Terminal  {} ({}) on {}  {visibility}",
            quick.callsign, quick.pane_id, quick.daemon_id,
        ));
    }

    // The machines, whether or not they are holding anything. A machine holding nothing is the
    // one worth seeing here: nothing above mentions it, and it is still attached and still
    // somewhere a pane can be made (`zeno pane new --daemon <id>`).
    for machine in machines {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.extend(daemon_lines(machine, local));
    }

    if lines.is_empty() {
        return "no daemon is attached, so this window is showing nothing".to_string();
    }
    lines.join("\n")
}

/// A drawn tab's heading: its row, and which pane it is zoomed on when it is.
fn drawn_tab_line(
    widths: &Widths,
    tab: &zeno_proto::RosterTab,
    layout: &zeno_proto::TabLayout,
) -> String {
    let mut heading = tab_line(widths, tab);
    if layout.zoomed_pane_ids.len() > 1 && tab.zoomed_pane_ids.len() < 2 {
        heading.push_str(&zoom_label(&layout.zoomed_pane_ids, layout.tab_tile_count));
    } else if !layout.zoomed_pane_id.is_empty() && tab.zoomed_pane_ids.is_empty() {
        heading.push_str("  ");
        heading.push_str(&styled(&format!("zoomed on {}", layout.zoomed_pane_id), QUIET));
    }
    heading
}

/// What `--layout` draws from: every tab's arrangement and every pane's size, from an answer
/// that asked for them. `None` from one that did not, which is drawn as the list it always was.
struct Drawing<'a> {
    layouts: BTreeMap<&'a str, &'a zeno_proto::TabLayout>,
    grids: BTreeMap<&'a str, &'a zeno_proto::PaneGrid>,
    keyboard: Option<&'a str>,
    active: Option<&'a zeno_proto::ViewChanged>,
    say_machine: bool,
}

impl<'a> Drawing<'a> {
    fn of(window: &'a Window, keyboard: Option<&'a str>, say_machine: bool) -> Option<Drawing<'a>> {
        if window.layouts.is_empty() {
            return None;
        }
        Some(Drawing {
            layouts: window.layouts.iter().map(|layout| (layout.tab_id.as_str(), layout)).collect(),
            grids: grids(window),
            keyboard,
            active: window.view.as_deref(),
            say_machine,
        })
    }

    fn layout(&self, tab: &str) -> Option<&'a zeno_proto::TabLayout> {
        self.layouts.get(tab).copied()
    }

    /// One tab's boxes, `width` columns wide.
    fn tab(
        &self,
        layout: &zeno_proto::TabLayout,
        tab: &zeno_proto::RosterTab,
        states: &BTreeMap<&str, &zeno_proto::PaneStateChanged>,
        width: usize,
    ) -> Vec<String> {
        let mut order: Vec<&str> = Vec::new();
        let zoomed = if layout.zoomed_pane_ids.is_empty() && !layout.zoomed_pane_id.is_empty() {
            std::slice::from_ref(&layout.zoomed_pane_id)
        } else {
            &layout.zoomed_pane_ids
        };
        let mut behind = Vec::new();
        let active = self
            .active
            .filter(|view| view.tab_id == layout.tab_id && view.zoomed_count > 0)
            .and_then(|view| view.tree.as_ref());
        let root = layout.tree.as_ref().and_then(|root| {
            if zoomed.is_empty() {
                return tree(root, &mut order, &|_| true);
            }
            let draws = |pane: &str| zoomed.iter().any(|zoomed| zoomed == pane);
            let mut all = Vec::new();
            tree(root, &mut all, &|_| true);
            if let Some(active) = active {
                let displayed = tree(active, &mut order, &|_| true);
                behind.extend(all.into_iter().filter(|pane| !order.contains(pane)));
                return displayed;
            }
            if all.iter().any(|pane| draws(pane)) {
                behind.extend(all.into_iter().filter(|pane| !draws(pane)));
                tree(root, &mut order, &draws)
            } else {
                tree(root, &mut order, &|_| true)
            }
        });
        let shares: BTreeMap<&str, &zeno_proto::PanePlace> =
            layout.places.iter().map(|place| (place.pane_id.as_str(), place)).collect();
        let mut unreachable = BTreeMap::new();
        if let Some(root) = layout.tree.as_ref() {
            unreachable_leaves(root, &mut unreachable);
        }
        let boxes: Vec<Lines> = order
            .iter()
            .map(|pane| {
                if let Some(daemon) = unreachable.get(pane) {
                    return vec![
                        vec![((*pane).to_string(), NAME)],
                        vec![("unreachable".to_string(), agent_style("unreachable"))],
                        vec![(format!("on {daemon}"), QUIET)],
                    ];
                }
                let row = tab.panes.iter().find(|row| row.pane_id == *pane);
                let agent = states.get(pane).copied();
                let size = match (self.grids.get(pane), shares.get(pane)) {
                    (Some(grid), _) => format!("{}x{}", grid.cols, grid.rows),
                    (None, Some(share)) => format!(
                        "{}% x {}%",
                        (share.width * 100.0).round(),
                        (share.height * 100.0).round()
                    ),
                    (None, None) => String::new(),
                };
                pane_box(pane, row, agent, &size, self.keyboard == Some(*pane), self.say_machine)
            })
            .collect();
        let mut lines = diagram::draw(root.as_ref(), &boxes, width);
        if !behind.is_empty() {
            lines.push(styled(&format!("behind the zoom: {}", behind.join(", ")), QUIET));
        }
        for float in &layout.floating {
            let Some((id, daemon)) = float_leaf(float) else { continue };
            let Some(placement) = float.placement.as_ref() else { continue };
            let Some(bounds) = placement.bounds.as_ref() else { continue };
            let pane = tab.panes.iter().find(|pane| pane.pane_id == id);
            let name = pane.map_or(id, callsign_or_id);
            let state = if placement.minimized {
                " · minimized"
            } else if pane.is_none() {
                " · unreachable"
            } else {
                ""
            };
            lines.push(format!(
                "floating {name} on {daemon} · {:.0}% × {:.0}% at {:.0}%, {:.0}%{state}",
                bounds.width_fraction * 100.0,
                bounds.height_fraction * 100.0,
                bounds.x_fraction * 100.0,
                bounds.y_fraction * 100.0,
            ));
        }
        lines
    }
}

fn float_leaf(float: &zeno_proto::ViewFloat) -> Option<(&str, &str)> {
    match float.leaf.as_ref()?.node.as_ref()? {
        zeno_proto::view_tree::Node::Pane(leaf) => {
            Some((&leaf.pane.as_ref()?.pane_id, &leaf.daemon_id))
        }
        zeno_proto::view_tree::Node::Unreachable(leaf) => Some((&leaf.pane_id, &leaf.daemon_id)),
        zeno_proto::view_tree::Node::Split(_) => None,
    }
}

/// What one pane's box says: its callsign, its label, what its agent is doing and how big it is, and
/// which machine it is on when more than one is attached.
fn pane_box(
    pane: &str,
    row: Option<&zeno_proto::RosterPane>,
    agent: Option<&zeno_proto::PaneStateChanged>,
    size: &str,
    keyboard: bool,
    say_machine: bool,
) -> Lines {
    let mut name = Vec::new();
    if keyboard {
        name.push(("▸ ".to_string(), NAME));
    }
    name.push((row.map_or(pane, callsign_or_id).to_string(), NAME));
    let mut lines = vec![name];
    if let Some(beside) = row.map(beside_callsign).filter(|beside| !beside.is_empty()) {
        lines.push(vec![(beside.to_string(), PLAIN)]);
    }
    if let Some(row) = row.filter(|row| !row.color.is_empty()) {
        lines.push(vec![(format!("color={}", row.color), QUIET)]);
    }
    let state = pane_state(row, agent);
    let mut doing = vec![(state.to_string(), agent_style(state))];
    if !size.is_empty() {
        doing.push((format!(" · {size}"), PLAIN));
    }
    lines.push(doing);
    if let Some(canvas) = row.and_then(zeno_proto::RosterPane::canvas)
        && !canvas.title.is_empty()
    {
        lines.push(vec![(canvas.title.clone(), PLAIN)]);
    }
    if let Some(group) =
        row.and_then(|row| row.conversation().filter(|group| beside_callsign(row) != group.group))
    {
        lines.push(vec![(group.group.clone(), PLAIN)]);
    }
    if say_machine && let Some(row) = row {
        lines.push(vec![(format!("on {}", row.daemon_id), QUIET)]);
    }
    lines
}

/// The panes `node` keeps in their places while their machines cannot be reached, with each
/// one's machine.
fn unreachable_leaves<'a>(node: &'a zeno_proto::ViewTree, found: &mut BTreeMap<&'a str, &'a str>) {
    match node.node.as_ref() {
        Some(zeno_proto::view_tree::Node::Unreachable(leaf)) => {
            found.insert(leaf.pane_id.as_str(), leaf.daemon_id.as_str());
        }
        Some(zeno_proto::view_tree::Node::Split(split)) => {
            for child in [split.first.as_deref(), split.second.as_deref()].into_iter().flatten() {
                unreachable_leaves(child, found);
            }
        }
        Some(zeno_proto::view_tree::Node::Pane(_)) | None => {}
    }
}

/// A tab's tree as the diagram draws it, naming its panes in `order` as they are met.
fn tree<'a>(
    node: &'a zeno_proto::ViewTree,
    order: &mut Vec<&'a str>,
    draws: &impl Fn(&str) -> bool,
) -> Option<diagram::Node> {
    let id = match node.node.as_ref()? {
        zeno_proto::view_tree::Node::Pane(leaf) => leaf.pane.as_ref()?.pane_id.as_str(),
        zeno_proto::view_tree::Node::Unreachable(leaf) => leaf.pane_id.as_str(),
        zeno_proto::view_tree::Node::Split(split) => {
            let first = split.first.as_deref().and_then(|child| tree(child, order, draws));
            let second = split.second.as_deref().and_then(|child| tree(child, order, draws));
            return match (first, second) {
                (Some(first), Some(second)) => Some(diagram::Node::Split {
                    columns: split.axis != "rows",
                    ratio: split.ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (only, None) | (None, only) => only,
            };
        }
    };
    if draws(id) {
        order.push(id);
        Some(diagram::Node::Pane(order.len() - 1))
    } else {
        None
    }
}

/// How wide to draw: the terminal's width when this is one, `COLUMNS` when that says, and 80
/// otherwise - kept between 40, below which no box holds a name, and 160, past which a diagram
/// is harder to read than it is accurate.
fn terminal_width() -> usize {
    let columns = terminal_columns()
        .or_else(|| std::env::var("COLUMNS").ok().and_then(|columns| columns.parse().ok()))
        .unwrap_or(80);
    columns.clamp(40, 160)
}

fn terminal_columns() -> Option<usize> {
    let mut size = libc::winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: TIOCGWINSZ writes one winsize into the struct handed to it and reads nothing else.
    let read = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &raw mut size) };
    (read == 0 && size.ws_col > 0).then_some(usize::from(size.ws_col))
}

/// Each pane's size in cells, by pane, from an answer that asked for the layout.
fn grids(window: &Window) -> BTreeMap<&str, &zeno_proto::PaneGrid> {
    window.grids.iter().map(|grid| (grid.pane_id.as_str(), grid)).collect()
}

/// What every row of a window's listing is drawn against: the columns' widths, what each pane's
/// agent is doing, the time the listing is as of, and whether rows say which machine they are on.
struct Rows<'a> {
    widths: &'a Widths,
    states: &'a BTreeMap<&'a str, &'a zeno_proto::PaneStateChanged>,
    now_ms: i64,
    say_machine: bool,
    helpers: &'a Helpers<'a>,
}

impl Rows<'_> {
    /// A tab's row and its panes' rows, `keyboard` marking the pane the keyboard is on.
    fn tab(
        &self,
        tab: &zeno_proto::RosterTab,
        keyboard: Option<&str>,
        drawn: bool,
        caption: bool,
    ) -> Vec<String> {
        let mut panes = tab.panes.iter().filter(|pane| !self.helpers.moved(pane)).peekable();
        if !caption && tab.color.is_empty() && panes.peek().is_none() {
            return Vec::new();
        }
        let mut lines = vec![tab_line(self.widths, tab)];
        for pane in panes {
            lines.push(self.pane(pane, keyboard == Some(pane.pane_id.as_str()), drawn, 0));
            self.helper_rows(pane, keyboard, drawn, 1, &mut lines);
        }
        lines
    }

    /// The rows of a pane's helpers, each under its parent one level further in.
    fn helper_rows(
        &self,
        parent: &zeno_proto::RosterPane,
        keyboard: Option<&str>,
        drawn: bool,
        depth: usize,
        lines: &mut Vec<String>,
    ) {
        for helper in self.helpers.under(parent) {
            lines.push(self.pane(helper, keyboard == Some(helper.pane_id.as_str()), drawn, depth));
            self.helper_rows(helper, keyboard, drawn, depth + 1, lines);
        }
    }

    /// One pane's row: which one has the keyboard in the gutter, then place, name, state, how long
    /// it has been in that state, and label.
    ///
    /// The keyboard is marked in the gutter rather than in a column of its own, the way any list
    /// marks the item you are on - a column would put eight blank spaces on every other row. Being
    /// off screen is a note after the label instead, because most panes are on screen and the
    /// exception is the thing worth saying.
    ///
    /// A pane is named by its callsign, which reaches it whatever it has been renamed, and a
    /// helper listed under its parent is indented a level for each generation.
    fn pane(
        &self,
        pane: &zeno_proto::RosterPane,
        has_keyboard: bool,
        drawn: bool,
        depth: usize,
    ) -> String {
        let (widths, now_ms, say_machine) = (self.widths, self.now_ms, self.say_machine);
        let agent = self.states.get(pane.pane_id.as_str()).copied();
        let state = pane_state(Some(pane), agent);
        let held = agent.map(|agent| held_for(display_since_ms(agent), now_ms)).unwrap_or_default();
        let mut line = format!(
            "  {}{}  {}  {}  {}  {}",
            if has_keyboard { styled("▸", NAME) + " " } else { "  ".to_string() },
            pad(&place(pane.place), widths.place, QUIET, Align::Right),
            pad(&Helpers::called(pane, depth), widths.name, PLAIN, Align::Left),
            pad(state, widths.state, agent_style(state), Align::Left),
            pad(&held, widths.held, QUIET, Align::Right),
            beside_callsign(pane),
        );
        let waiting =
            agent.and_then(|agent| agent.facts.as_ref()).map(|facts| facts.waiting.as_str());
        // What it waits on says more than its title while it waits, and the two would crowd a line.
        // An unreachable pane shows neither: its title is the last one its daemon had, and would
        // read as what the pane is doing now.
        let subtitle = pane.conversation().map_or_else(
            || pane.canvas().map_or(pane.subtitle.as_str(), |canvas| canvas.title.as_str()),
            |group| if beside_callsign(pane) == group.group { "" } else { group.group.as_str() },
        );
        let subtitle = agent
            .and_then(displayed_program)
            .and_then(|report| {
                [&report.message, &report.title].into_iter().find(|text| !text.is_empty())
            })
            .map_or(subtitle, String::as_str);
        // A window's subtitle is the question while the pane asks, and the notes say it too.
        let question = agent.and_then(asks_words);
        let subtitle = if question.as_deref() == Some(subtitle) { "" } else { subtitle };
        let crash = agent
            .and_then(|agent| agent.episodes.as_deref())
            .and_then(|episodes| episodes.crash.as_ref())
            .filter(|_| state == "crashed");
        match (waiting.filter(|waiting| state == "waiting" && !waiting.is_empty()), crash) {
            (Some(waiting), _) => line.push_str(&styled(&format!(" · on {waiting}"), QUIET)),
            (None, Some(crash)) => {
                let signal = match crash.signal.as_str() {
                    "" => String::new(),
                    signal => format!(" ({signal})"),
                };
                line.push_str(&styled(&format!(" · exit {}{signal}", crash.exit_status), QUIET));
            }
            (None, None)
                if !subtitle.is_empty() && (state != "unreachable" || pane.canvas().is_some()) =>
            {
                line.push_str(&styled(&format!(" · {subtitle}"), QUIET));
            }
            (None, None) => {}
        }
        if !pane.color.is_empty() {
            line.push_str(&styled(&format!("  color={}", pane.color), QUIET));
        }
        if let Some(agent) = agent {
            for said in agent_notes(agent) {
                line.push_str(&styled(&format!("  {said}"), QUIET));
            }
        }
        match self.helpers.count(pane) {
            0 => {}
            1 => line.push_str(&styled("  1 helper", QUIET)),
            count => line.push_str(&styled(&format!("  {count} helpers"), QUIET)),
        }
        let hidden = self.helpers.hidden.contains(pane.pane_id.as_str());
        match (depth > 0 && hidden, pane.quiet) {
            (true, true) => line.push_str(&styled("  (hidden, quiet)", QUIET)),
            (true, false) => line.push_str(&styled("  (hidden)", QUIET)),
            (false, true) => line.push_str(&styled("  (quiet)", QUIET)),
            (false, false) => {}
        }
        // Only a window draws panes, so with none there is nothing to be off screen from.
        if drawn && !hidden && !pane.on_screen {
            line.push_str(&styled("  (off screen)", QUIET));
        }
        if pane.show_in_sidebar == Some(false) {
            line.push_str(&styled("  (not in the sidebar)", QUIET));
        }
        // A helper not listed under its parent - in a tab of the window's, or with its parent gone
        // or out of sight - still says whose it is.
        if depth == 0 && !pane.parent.is_empty() {
            let parent = self.helpers.name_of(&pane.parent);
            line.push_str(&styled(&format!("  (helper of {parent})"), QUIET));
        }
        // Last on the row and only with more than one machine attached, because a tab may span two
        // and the pane is the only thing that can say which. On one machine it is on every row and
        // says nothing.
        if say_machine {
            line.push_str(&styled(&format!("  ({})", pane.daemon_id), QUIET));
        }
        if let Some(agent) = agent.filter(|agent| agent.state != "unreachable") {
            for decoration in &agent.decorations {
                let progress = decoration
                    .progress_percent
                    .map_or_else(String::new, |percent| format!(" {percent}%"));
                line.push_str(&styled(&format!("\n      {}{progress}", decoration.text), QUIET));
            }
        }
        line
    }
}

/// Which helpers a window's listing prints under their parent's row.
///
/// Hidden helpers can also be nested under a parent listed in another window. A shown helper is
/// eligible when its window's roster assigns it a place under its parent. Layout diagrams show
/// physical tabs, so a pane inside a diagram is never repeated in an indented row.
#[derive(Default)]
struct Helpers<'a> {
    /// Each parent's helpers that are listed under it, in the order the listing meets them.
    under: BTreeMap<&'a str, Vec<&'a zeno_proto::RosterPane>>,
    /// Every helper in `under`, which its own tab no longer lists, with how far in its row is.
    moved: BTreeMap<&'a str, (&'a zeno_proto::RosterPane, usize)>,
    hidden: BTreeSet<&'a str>,
    /// How many helpers each parent has anywhere in the answer, moved or not.
    counts: BTreeMap<&'a str, usize>,
    /// What every pane in the answer is called, for a helper to name its parent by.
    names: BTreeMap<&'a str, &'a str>,
}

impl<'a> Helpers<'a> {
    fn of(window: &'a Window, others: Others, drawing: Option<&Drawing<'_>>) -> Helpers<'a> {
        let drawn = |tab: &zeno_proto::RosterTab| {
            drawing.is_some_and(|drawing| drawing.layout(&tab.tab_id).is_some())
        };
        let other_tabs = window.windows.iter().filter(|other| others.include(other));
        let hidden: Vec<&zeno_proto::RosterPane> =
            hidden_tabs(window).flat_map(|tab| tab.panes.iter()).collect();
        let listed: Vec<_> = tabs(window)
            .chain(other_tabs.flat_map(|other| other.tabs.iter()))
            .filter(|tab| !drawn(tab))
            .chain(hidden_tabs(window))
            .flat_map(|tab| &tab.panes)
            .collect();
        let every = tabs(window)
            .chain(window.windows.iter().flat_map(|other| other.tabs.iter()))
            .flat_map(|tab| tab.panes.iter())
            .chain(hidden.iter().copied());

        let mut helpers = Helpers {
            hidden: hidden.iter().map(|pane| pane.pane_id.as_str()).collect(),
            ..Helpers::default()
        };
        // A parent nothing lists: one that has closed, by the callsign it can still be reopened
        // by, or else by what its helpers recorded of it.
        for orphan in window.panes.iter().filter_map(|pane| pane.episodes.as_ref()?.orphan.as_ref())
        {
            if let Some(label) = &orphan.parent_label {
                helpers.names.insert(&orphan.parent, label);
            }
        }
        for (parent, callsign) in &window.parent_callsigns {
            helpers.names.insert(parent, callsign);
        }
        for pane in every {
            helpers.names.insert(&pane.pane_id, callsign_or_id(pane));
            if !pane.parent.is_empty() {
                *helpers.counts.entry(&pane.parent).or_default() += 1;
            }
        }
        let ids: Vec<&str> = listed.iter().map(|pane| pane.pane_id.as_str()).collect();
        let mut candidates: Vec<_> = listed
            .into_iter()
            .filter(|pane| !pane.under.is_empty() || helpers.hidden.contains(pane.pane_id.as_str()))
            .collect();
        candidates.sort_by_key(|pane| pane.helper_order);
        let parents: Vec<(&str, Option<&str>)> = candidates
            .iter()
            .map(|pane| {
                let parent = if helpers.hidden.contains(pane.pane_id.as_str()) {
                    &pane.parent
                } else {
                    &pane.under
                };
                (pane.pane_id.as_str(), Some(parent.as_str()).filter(|m| !m.is_empty()))
            })
            .collect();
        let by_id: BTreeMap<&str, &zeno_proto::RosterPane> =
            candidates.iter().map(|pane| (pane.pane_id.as_str(), *pane)).collect();
        for nested in zeno_core::helpers::nest(&ids, &parents) {
            let helper = by_id[nested.helper];
            helpers.moved.insert(&helper.pane_id, (helper, nested.depth));
            helpers.under.entry(nested.under).or_default().push(helper);
        }
        helpers
    }

    fn moved(&self, pane: &zeno_proto::RosterPane) -> bool {
        self.moved.contains_key(pane.pane_id.as_str())
    }

    fn under(&self, parent: &zeno_proto::RosterPane) -> &[&'a zeno_proto::RosterPane] {
        self.under.get(parent.pane_id.as_str()).map_or(&[], Vec::as_slice)
    }

    fn count(&self, parent: &zeno_proto::RosterPane) -> usize {
        self.counts.get(parent.pane_id.as_str()).copied().unwrap_or_default()
    }

    /// A parent by its callsign, or by its id when the answer does not say what it is called.
    fn name_of<'b>(&'b self, parent: &'b str) -> &'b str {
        self.names.get(parent).copied().unwrap_or(parent)
    }

    /// Each helper listed under its parent, with how many levels in its row is.
    fn rows(&self) -> impl Iterator<Item = (&'a zeno_proto::RosterPane, usize)> + '_ {
        self.moved.values().copied()
    }

    /// What a row names a pane by: its callsign, indented a level for each generation of
    /// helper.
    fn called(pane: &zeno_proto::RosterPane, depth: usize) -> String {
        format!("{}{}", "  ".repeat(depth), callsign_or_id(pane))
    }
}

/// The callsign a pane answers to, or its id from a daemon that draws none.
fn callsign_or_id(pane: &zeno_proto::RosterPane) -> &str {
    if pane.callsign.is_empty() { &pane.pane_id } else { &pane.callsign }
}

/// What follows a pane's callsign: its label with the callsign taken out, so it is said once.
fn beside_callsign(pane: &zeno_proto::RosterPane) -> &str {
    if pane.callsign.is_empty() { &pane.label } else { &pane.beside_callsign }
}

/// A machine's heading, and beneath it what would end with the daemon behind it.
///
/// Two lines rather than one, and the second is the one this was missing. A person deciding
/// whether a herdr process was safe to end, when Zeno ran herdr, could not pair a pid with the
/// work it held, so the choice was made on age, and age picks the wrong process (kan
/// a_28YghIUw2). Zeno started the daemon or chose to attach to it, so it can simply say.
fn daemon_lines(machine: &zeno_proto::Machine, local: &Local) -> Vec<String> {
    let mut lines = vec![daemon_line(&machine.daemon_id, &machine.state, &machine.detail)];
    let where_it_runs =
        if machine.host.is_empty() { "this machine".to_string() } else { machine.host.clone() };
    // Whether Zeno started it, because that is the difference between ending something this
    // window made and ending something it found somebody else's agents already inside.
    let whose = if machine.started_by_zeno { "started by Zeno" } else { "already running" };
    let holding = match (machine.panes, machine.directories.as_slice()) {
        (0, _) => "no panes".to_string(),
        (1, [only]) => format!("1 pane in {only}"),
        (count, []) => format!("{count} panes"),
        (count, directories) => format!("{count} panes in {}", directories.join(", ")),
    };
    // The swatch's color as text rather than painted: what the CLI paints is the terminal's
    // sixteen, and a hex triple is not one of them.
    let color =
        if machine.color.is_empty() { String::new() } else { format!(" · {}", machine.color) };
    let round_trip =
        machine.round_trip_ms.map(|ms| format!(" · answered in {ms} ms")).unwrap_or_default();
    lines.push(styled(
        &format!("  {where_it_runs} · {whose} · {holding}{color}{round_trip}"),
        QUIET,
    ));
    lines.push(styled(&format!("  {}", machine.socket), QUIET));
    for stale in local.stale_copies_on(machine) {
        lines.push(styled(&format!("  {}", stale.warning), QUIET));
    }
    if local.daemons_without_scoped_compaction.contains(&machine.socket) {
        lines.push(styled(
            "  Update Zeno on this daemon's machine to apply compaction nudges and thresholds \
             set by harness or directory.",
            WARNING,
        ));
    }
    // A built-in plugin stopping costs what Zeno ships, compaction among it, so it is drawn as
    // a warning; one the person added is said quietly.
    for plugin in local.troubled_plugins.get(&machine.socket).into_iter().flatten() {
        let line = format!("  plugin {} {}: {}", plugin.name, plugin.health, plugin.problem);
        lines.push(styled(&line, if plugin.built_in { WARNING } else { QUIET }));
    }
    lines
}

const WARNING: Style = Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Yellow)));

fn daemon_line(daemon: &str, state: &str, detail: &str) -> String {
    let mut line = format!("{}  {}", styled(daemon, NAME), styled(state, health_style(state)));
    if !detail.is_empty() {
        line.push_str("  ");
        line.push_str(&styled(detail, QUIET));
    }
    line
}

/// One tab's row: its place, its name, what to call it, and whether anything is showing it.
///
/// Place then name, the order a pane row uses. Not aligned with the pane rows under it, which are
/// a level in rather than a column beside; padded so that the labels line up between tabs when two
/// daemons spell their ids to different lengths.
///
/// The name is what `zeno tab` takes, which is why it is drawn at all - a row somebody can read
/// and not act on is what this said before tabs were named.
fn tab_line(widths: &Widths, tab: &zeno_proto::RosterTab) -> String {
    let mut line = format!(
        "{} {}  {}",
        styled("tab", QUIET),
        place(tab.place),
        pad(&tab.tab_id, widths.name, PLAIN, Align::Left),
    );
    if !tab.label.is_empty() {
        line.push_str("  ");
        line.push_str(&tab.label);
    }
    if !tab.color.is_empty() {
        line.push_str(&styled(&format!("  color={}", tab.color), QUIET));
    }
    if tab.on_screen {
        line.push_str("  ");
        line.push_str(&styled("on screen", QUIET));
    }
    if !tab.zoomed_pane_ids.is_empty() {
        line.push_str(&zoom_label(&tab.zoomed_pane_ids, tab.tab_tile_count));
    }
    line
}

/// A place as a row prints it: blank for another window's tab or pane, which is that window's to
/// number, so a person does not press a chord here for a number that means something there.
fn place(place: u32) -> String {
    if place == 0 { " ".to_string() } else { place.to_string() }
}

/// What else is worth a glance about a pane's agent, each a few words: a program that has
/// stopped reading, how full its context is, its sub-agents, whether its screen can be read, an
/// adapter that could report and does not, a bell nobody heard, and a program's progress. For a
/// pane whose daemon cannot be reached, only what it read before.
///
/// The model and the cost are left to `--json`: they change what somebody does next less often
/// than they would lengthen every line.
fn agent_notes(agent: &zeno_proto::PaneStateChanged) -> Vec<String> {
    // Everything else here is a claim about the present, which a window that cannot reach the
    // pane's daemon cannot make. What the pane read before is the one thing worth keeping.
    if agent.state == "unreachable" {
        return (!agent.last_state.is_empty())
            .then(|| format!("(was {})", agent.last_state))
            .into_iter()
            .collect();
    }
    let mut notes = Vec::new();
    // On a recognized agent pane with `trust_osc_7501`, OSC 7501 can override the displayed state
    // while `pane wait --until` still follows detector state. Show both when they differ. Plain
    // panes always have detector state `"unknown"` (even with `state_source == Process` after an
    // agent exits) and must not print a detector note.
    if agent.state != "unknown"
        && agent.state_source() != zeno_proto::PaneStateSource::Unspecified
        && display_state(agent) != agent.state
    {
        notes.push(format!("(detector: {})", agent.state));
    }
    // First, since it says why the state is what it is.
    if let Some(words) = asks_words(agent) {
        notes.push(format!("({words})"));
    }
    // Next, since it says why too. On any pane, agent or not: a shell's
    // program that stopped reading is just as unable to take what is sent to it.
    if let Some(unread) = &agent.unread_input {
        notes.push(format!("({} has not read {} of input)", unread.program, bytes(unread.bytes)));
    }
    if let Some(facts) = &agent.facts {
        if let Some(used) = facts.context_used {
            notes.push(format!("{used:.0}% context"));
        }
        match facts.subagents {
            0 => {}
            1 => notes.push("1 sub-agent".to_string()),
            count => notes.push(format!("{count} sub-agents")),
        }
    }
    if let Some(covered) = &agent.prompt_covered_by {
        notes.push(format!("(prompt covered by {covered})"));
    }
    if let Some(held) = &agent.wake_held {
        notes.push(format!("(a wake waits: {held})"));
    }
    if agent.unreadable {
        notes.push("(cannot read the screen)".to_string());
    }
    let queued = match agent.compaction.as_str() {
        "queued" => Some("compaction"),
        "follow_up" => Some("follow-up"),
        _ => None,
    };
    if let Some(queued) = queued {
        let subagents = agent.facts.as_ref().map_or(0, |facts| facts.subagents);
        let agents_own = agent.asks.as_ref().map_or(&agent.state, |asks| &asks.agent_state);
        let waits = AgentState::from_backend(agents_own).line_waits_for(subagents);
        notes.push(format!("({queued} queued, waiting for {waits})"));
    }
    if agent.episodes.as_ref().is_some_and(|episodes| episodes.closes_after_turn) {
        notes.push("(closes after this turn)".to_string());
    }
    // Only where there is an adapter to install: a harness without one is silent by nature.
    if agent.adapter == "silent" {
        notes.push("(adapter not reporting)".to_string());
    }
    if agent.rang {
        notes.push("(bell)".to_string());
    }
    if let Some(progress) = &agent.progress {
        match (progress.state.as_str(), progress.percent) {
            ("error", _) => notes.push("(progress failed)".to_string()),
            ("running" | "paused", Some(percent)) => notes.push(format!("({percent}% done)")),
            _ => {}
        }
    }
    notes
}

fn bytes(count: u32) -> String {
    if count == 1 { "1 byte".to_string() } else { format!("{count} bytes") }
}

/// What each word means at a glance, so a window with fifteen panes can be read without counting.
///
/// The legend is the window's rather than this file's: `PaneAppearance.borderColor` in
/// `Sources/ZenoMac/PaneChrome.swift` decides it and `docs/architecture.md` states it with the
/// reasoning. The two disagreed once - working green here and blue there, done the other way about -
/// and the cost was not a wrong pixel but a person learning the colours could not be trusted.
/// Nothing checks them across the language line, so a row that moves here moves in both.
///
/// Blocked is yellow because the sixteen have no orange: the medium's limit, not a second opinion.
/// And what is named is a slot rather than a pixel, so a user who repaints `[colors] palette`
/// repaints the legend, which is theirs to do.
///
/// Working is cyan rather than the blue it was, and the argument for moving it is partly this
/// file's own: plain ANSI blue is the least legible of the sixteen on a dark background, and
/// working is the state a window spends most of its time in.
///
/// Waiting is blue, the nearest of the sixteen to the window's indigo. Blue's legibility cost
/// matters less here than it did for working: a waiting agent needs nobody, so its row is one
/// to skip rather than to find.
///
/// Stuck is magenta, which no other state has and the window's purple is nearest to: an agent that
/// will not go on until somebody frees its program. Not red, which the window keeps for a nearly
/// full context ring so that a ring is never read as an agent asking for something.
///
/// Only the states worth a colour get one. `unknown` is the ordinary answer for a pane running a
/// shell rather than an agent, and colouring it would put a signal on almost every row; `idle` goes
/// bare for the reason the window draws it no border, that no colour is what resting looks like in
/// a list of words and the row already prints the word.
fn agent_style(state: &str) -> Style {
    match state {
        "working" => Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Cyan))),
        "blocked" => Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Yellow))),
        "stuck" => Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Magenta))),
        "done" => Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Green))),
        "error" | "crashed" => Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Red))),
        "waiting" => Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Blue))),
        _ => QUIET,
    }
}

/// A stale mirror looks exactly like a live one, so the one word that says which is coloured for it.
fn health_style(state: &str) -> Style {
    match state {
        "connected" => Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Green))),
        "stale" => Style::new().fg_color(Some(anstyle::Color::Ansi(AnsiColor::Yellow))),
        _ => ERROR,
    }
}

#[derive(Debug, Clone, Copy)]
enum Align {
    Left,
    Right,
}

fn styled(text: &str, style: Style) -> String {
    format!("{}{text}{}", style.render(), style.render_reset())
}

/// A styled cell padded to a column, measured as a terminal would measure it.
///
/// By display width rather than by character count, because a pane called `🤖 A` is three columns
/// wide and two characters long - and a whole window of agents named that way would step one
/// column further out of line per row.
fn pad(text: &str, width: usize, style: Style, align: Align) -> String {
    let blank = " ".repeat(width.saturating_sub(text.width()));
    match align {
        Align::Left => format!("{}{}", styled(text, style), blank),
        Align::Right => format!("{}{}", blank, styled(text, style)),
    }
}

/// How wide each column has to be to hold every row.
///
/// Measured over the whole window rather than per tab, so the columns line up down the page - the
/// list is read as one list even though it is drawn in groups. `name` measures tab names as well as
/// pane names, so that a window whose two daemons spell their ids to different lengths still lines
/// its labels up.
struct Widths {
    place: usize,
    name: usize,
    state: usize,
    held: usize,
}

impl Widths {
    fn across(
        window: &Window,
        states: &BTreeMap<&str, &zeno_proto::PaneStateChanged>,
        now_ms: i64,
        helpers: &Helpers<'_>,
    ) -> Widths {
        let mut widths = Widths { place: 1, name: 0, state: 0, held: 0 };
        let mut fit = |pane: &zeno_proto::RosterPane, depth: usize| {
            widths.place = widths.place.max(pane.place.to_string().width());
            widths.name = widths.name.max(Helpers::called(pane, depth).width());
            let agent = states.get(pane.pane_id.as_str());
            let state = pane_state(Some(pane), agent.copied());
            widths.state = widths.state.max(state.width());
            let held =
                agent.map(|agent| held_for(display_since_ms(agent), now_ms)).unwrap_or_default();
            widths.held = widths.held.max(held.width());
        };
        // A helper listed under its parent is a row among the window's own, so it is measured
        // with them.
        for (helper, depth) in helpers.rows() {
            fit(helper, depth);
        }
        for tab in tabs(window) {
            for pane in &tab.panes {
                fit(pane, 0);
            }
        }
        for tab in tabs(window) {
            widths.name = widths.name.max(tab.tab_id.width());
        }
        widths
    }
}

/// What an agent says about itself, with what it has not said as null rather than as zero: an
/// agent that never reported its context has not used none of it.
fn facts_json(facts: &zeno_proto::AgentFacts) -> Value {
    let said = |text: &str| if text.is_empty() { Value::Null } else { json!(text) };
    json!({
        "context_used": facts.context_used,
        "context_tokens": facts.context_tokens,
        "context_window_tokens": facts.context_window_tokens,
        "subagents": facts.subagents,
        "model": said(&facts.model),
        "effort": said(&facts.effort),
        "cost_usd": facts.cost_usd,
        "other": facts.other,
    })
}

/// How long something has held since `since_ms`, in the one largest unit that fits: `45s`,
/// `12m`, `3h`, `2d`.
///
/// One unit, because a row read at a glance wants "blocked 40m" and nothing finer - somebody
/// deciding which agent has waited longest is comparing orders of magnitude. Empty for zero,
/// which is a window too old to say or a daemon that did not see the state begin, and a clock
/// that has gone backwards reads as `0s` rather than as a negative.
fn held_for(since_ms: i64, now_ms: i64) -> String {
    if since_ms == 0 {
        return String::new();
    }
    let seconds = (now_ms - since_ms).max(0) / 1000;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// Milliseconds since the epoch, read once per answer so every row is measured from one moment.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

fn observed_ms(at_ms: i64) -> Option<i64> {
    (at_ms != 0).then_some(at_ms)
}

#[allow(clippy::cast_precision_loss)]
fn since_json(since_ms: i64) -> Value {
    if since_ms == 0 { Value::Null } else { json!(since_ms as f64 / 1000.0) }
}

/// A tab this window neither places nor draws - another window's, or a hidden one - with its
/// panes and what each is doing.
fn unplaced_tab_json(
    tab: &zeno_proto::RosterTab,
    states: &BTreeMap<&str, &zeno_proto::PaneStateChanged>,
    hidden: bool,
) -> Value {
    json!({
        "tab": tab.tab_id,
        "daemons": tab.daemon_ids,
        "label": tab.label,
        "given_name": tab.given_name,
        "color": (!tab.color.is_empty()).then_some(&tab.color),
        "panes": tab.panes.iter().map(|pane| with_pane(json!({
            "pane": pane.pane_id,
            "callsign": (!pane.callsign.is_empty()).then_some(&pane.callsign),
            "daemon": pane.daemon_id,
            "label": pane.label,
            "quiet": pane.quiet,
            "parent": parent_json(pane),
            "layout": if hidden { "hidden" } else { "tiled" },
        }), pane, states.get(pane.pane_id.as_str()).copied())).collect::<Vec<Value>>(),
    })
}

/// The rows `panes` adds after this window's own, so one filter reads across every pane the plain
/// answer lists: each other window's, then the hidden ones, which no window holds.
fn unplaced_panes<'a>(
    window: &'a Window,
    others: Others,
    states: &'a BTreeMap<&str, &zeno_proto::PaneStateChanged>,
) -> impl Iterator<Item = Value> + 'a {
    let elsewhere =
        window.windows.iter().filter(move |other| others.include(other)).flat_map(move |other| {
            other.tabs.iter().flat_map(move |tab| {
                tab.panes.iter().map(move |pane| {
                    unplaced_pane_json(tab, pane, states, Some(other.name.as_str()), false)
                })
            })
        });
    let hidden = hidden_tabs(window).flat_map(move |tab| {
        tab.panes.iter().map(move |pane| unplaced_pane_json(tab, pane, states, None, true))
    });
    elsewhere.chain(hidden)
}

/// A pane in a tab this window neither places nor draws, as a row of the window's `panes`:
/// with the window holding it, or none for a hidden one, and no place, screen or keyboard here.
fn unplaced_pane_json(
    tab: &zeno_proto::RosterTab,
    pane: &zeno_proto::RosterPane,
    states: &BTreeMap<&str, &zeno_proto::PaneStateChanged>,
    window: Option<&str>,
    hidden: bool,
) -> Value {
    with_pane(
        json!({
            "pane": pane.pane_id,
            "callsign": (!pane.callsign.is_empty()).then_some(&pane.callsign),
            "window": window,
            "place": 0,
            "daemon": pane.daemon_id,
            "tab": tab.tab_id,
            "label": pane.label,
            "subtitle": pane.subtitle,
            "quiet": pane.quiet,
            "parent": parent_json(pane),
            "on_screen": false,
            "layout": if hidden { "hidden" } else { "tiled" },
            "keyboard": false,
            "rect": Value::Null,
        }),
        pane,
        states.get(pane.pane_id.as_str()).copied(),
    )
}

/// A pane floating over this window, as a row of the window's `panes`: in no tab, with no place
/// among the tiles, and on screen unless it is minimized. `floating` says where.
fn window_float_json(
    pane: &zeno_proto::RosterPane,
    states: &BTreeMap<&str, &zeno_proto::PaneStateChanged>,
    window: Option<&str>,
    keyboard: bool,
) -> Value {
    let mut row = with_pane(
        json!({
            "pane": pane.pane_id,
            "callsign": (!pane.callsign.is_empty()).then_some(&pane.callsign),
            "window": window,
            "place": 0,
            "daemon": pane.daemon_id,
            "tab": Value::Null,
            "label": pane.label,
            "subtitle": pane.subtitle,
            "quiet": pane.quiet,
            "parent": parent_json(pane),
            "on_screen": pane.on_screen,
            "keyboard": keyboard,
            "rect": Value::Null,
        }),
        pane,
        states.get(pane.pane_id.as_str()).copied(),
    );
    row["layout"] = "window_float".into();
    row
}

/// The id of the pane that made this one as its helper, or null for a pane nobody made as one.
fn parent_json(pane: &zeno_proto::RosterPane) -> Value {
    if pane.parent.is_empty() { Value::Null } else { json!(pane.parent) }
}

fn with_pane(
    row: Value,
    pane: &zeno_proto::RosterPane,
    agent: Option<&zeno_proto::PaneStateChanged>,
) -> Value {
    use zeno_core::pane_type::Content;
    use zeno_proto::roster_pane::Kind;

    let mut row = with_agent(row, agent);
    if !pane.given_name.is_empty() {
        row["name"] = json!(pane.given_name);
    }
    if let Some(fields) = row.as_object_mut() {
        for key in ["callsign", "parent", "session"] {
            if fields.get(key).is_some_and(Value::is_null) {
                fields.remove(key);
            }
        }
    }
    if let Some(float) = &pane.floating {
        row["layout"] = "floating".into();
        row["floating"] = json!({
            "bounds": float.bounds.as_ref().map(|bounds| json!({
                "x_fraction": bounds.x_fraction, "y_fraction": bounds.y_fraction,
                "width_fraction": bounds.width_fraction, "height_fraction": bounds.height_fraction,
            })),
            "stack_index": float.stack_index,
            "minimized": float.minimized,
        });
    }
    row["color"] = json!((!pane.color.is_empty()).then_some(&pane.color));
    let said = |text: &str| (!text.is_empty()).then(|| text.to_string());
    row["type"] = json!(said(&pane.r#type));
    row["type_source"] = json!(said(&pane.type_source));
    row["type_title"] = json!(said(&pane.type_title));
    row["content"] = match &pane.kind {
        Some(Kind::Terminal(_)) => Content::Shell.as_str().into(),
        Some(Kind::Rows(_)) => Content::Rows.as_str().into(),
        Some(Kind::Canvas(canvas)) => {
            row["canvas"] = json!({
                "kind": (canvas.revision > 0).then(|| canvas_kind(canvas.kind())),
                "title": canvas.title,
                "revision": canvas.revision,
            });
            Content::Web.as_str().into()
        }
        Some(Kind::Conversation(group)) => {
            row["conversation"] = conversation_json(group);
            Content::Conversation.as_str().into()
        }
        None => Value::Null,
    };
    row
}

fn conversation_json(target: &zeno_proto::ConversationTarget) -> Value {
    json!({ "daemon": target.daemon, "group": target.group })
}

fn decoration_json(decoration: &zeno_proto::PaneDecoration) -> Value {
    use zeno_proto::pane_decoration::{Kind, Tone};

    let kind = match decoration.kind() {
        Kind::Badge => "badge",
        Kind::Subtitle => "subtitle",
        Kind::Status => "status",
        Kind::Unspecified => "unspecified",
    };
    let tone = match decoration.tone() {
        Tone::Info => "info",
        Tone::Ok => "ok",
        Tone::Warn => "warn",
        Tone::Error => "error",
        Tone::Neutral | Tone::Unspecified => "neutral",
    };
    json!({
        "plugin": decoration.plugin, "key": decoration.key, "kind": kind,
        "text": decoration.text, "tone": tone, "progress_percent": decoration.progress_percent,
        "color": (!decoration.color.is_empty()).then_some(&decoration.color),
    })
}

/// A pane's row with what its agent is doing added, the same fields wherever the pane is listed:
/// a script that reads `unread_input` off a pane in this window reads it off a hidden one too.
///
/// An unreachable pane leaves out every field that would read as the present - its facts, its
/// progress, its unread input, a bell, whether it reports, and its title - so a filter such as
/// `.facts.context_used > 80` does not find an agent that may be gone. `last_state` says what it
/// was.
fn with_agent(mut row: Value, agent: Option<&zeno_proto::PaneStateChanged>) -> Value {
    let source =
        agent.map(|agent| agent.state_source().as_str()).filter(|source| !source.is_empty());
    let statuses = agent.and_then(|agent| agent.program_status.as_deref());
    let display = agent.and_then(displayed_program);
    if let Some(agent) =
        agent.filter(|agent| agent.state != "unreachable" && !agent.decorations.is_empty())
    {
        row["decorations"] =
            json!(agent.decorations.iter().map(decoration_json).collect::<Vec<_>>());
    }
    let said = json!({
        "state": agent.map_or("unknown", |agent| agent.state.as_str()),
        "state_source": source,
        "display_state": agent.map_or("unknown", display_state),
        "display_state_source": display.map_or(source, |record| Some(program_source(record))),
        "display_program_status_id": display.map(|record| &record.id),
        "program_status": statuses.into_iter().flat_map(|status| &status.records).map(|record| {
            json!({
                "id": record.id,
                "source": program_source(record),
                "state": record.state().as_str(),
                "kind": Some(record.kind().as_str()).filter(|kind| !kind.is_empty()),
                "app": Some(&record.app).filter(|app| !app.is_empty()),
                "title": Some(&record.title).filter(|title| !title.is_empty()),
                "message": Some(&record.message).filter(|message| !message.is_empty()),
                "progress_percent": record.progress_percent,
                "since_ms": record.since_ms,
            })
        }).collect::<Vec<_>>(),
        "last_state": agent.map(|agent| agent.last_state.as_str()).filter(|last| !last.is_empty()),
        "state_since_ms": agent.and_then(|agent| observed_ms(agent.state_since_ms)),
        "context_generation": agent.map(|agent| agent.context_generation),
        "last_input_at_ms": agent.and_then(|agent| agent.last_input_at_ms),
        "reported": agent.is_some_and(|agent| agent.reported),
        "unreadable": agent.is_some_and(|agent| agent.unreadable),
        "prompt_covered_by": agent.and_then(|agent| agent.prompt_covered_by.as_deref()),
        "wake_held": agent.and_then(|agent| agent.wake_held.as_deref()),
        "asks": agent.map_or(Value::Null, asks_json),
        "facts": agent.and_then(|agent| agent.facts.as_deref()).map_or(Value::Null, facts_json),
        "progress": agent.and_then(|agent| agent.progress.as_ref()).map_or(Value::Null, |progress| {
            json!({ "state": progress.state, "percent": progress.percent })
        }),
        "rang": agent.is_some_and(|agent| agent.rang),
        "adapter": agent.map(|agent| agent.adapter.as_str()).filter(|adapter| !adapter.is_empty()),
        "markable_unread": agent.is_some_and(|agent| agent.markable_unread),
        "unread_input": agent.and_then(|agent| agent.unread_input.as_ref()).map_or(Value::Null, |unread| {
            json!({
                "number": unread.number,
                "bytes": unread.bytes,
                "since_ms": observed_ms(unread.since_ms),
                "program": unread.program,
                "pid": unread.pid,
            })
        }),
        "session": agent.map(|agent| agent.session_id.as_str()).filter(|session| !session.is_empty()),
        "resume": agent.and_then(|agent| agent.resume.as_ref()).map_or(Value::Null, |resume| {
            json!({
                "command": resume.command,
                "uncarried": Some(&resume.uncarried).filter(|why| !why.is_empty()),
            })
        }),
    });
    if let (Value::Object(row_fields), Value::Object(said)) = (&mut row, said) {
        row_fields.extend(said);
        row_fields.extend(pane_episode_fields(agent.and_then(|agent| agent.episodes.as_deref())));
        // Absent rather than null from a daemon that says none: null is a threshold that is off.
        if let Some(thresholds) = agent.and_then(|agent| agent.thresholds.as_ref())
            && let Value::Object(thresholds) = thresholds_json(thresholds)
        {
            row_fields.extend(thresholds);
        }
        if agent.is_some_and(|agent| agent.state == "unreachable") {
            for stale in [
                "facts",
                "progress",
                "unread_input",
                "rang",
                "reported",
                "program_status",
                "display_program_status_id",
                "subtitle",
                "prompt_covered_by",
                "wake_held",
                "asks",
                "rest",
                "block",
                "wait",
                "last_input_at_ms",
            ] {
                row_fields.remove(stale);
            }
        }
    }
    row
}

fn pane_episode_fields(
    episodes: Option<&zeno_proto::PaneEpisodes>,
) -> serde_json::Map<String, Value> {
    match json!({
        "in_reach": episodes.and_then(|episodes| episodes.in_reach),
        "compacting_itself": episodes.is_some_and(|episodes| episodes.compacting_itself),
        "pending": episodes.into_iter().flat_map(|episodes| &episodes.pending).filter_map(|&kind| {
            match zeno_proto::PanePending::try_from(kind).ok()? {
                zeno_proto::PanePending::Compaction => Some("compaction"),
                zeno_proto::PanePending::FollowUp => Some("follow_up"),
                zeno_proto::PanePending::Line => Some("line"),
                zeno_proto::PanePending::Unspecified => None,
            }
        }).collect::<Vec<_>>(),
        "closes_after_turn": episodes.is_some_and(|episodes| episodes.closes_after_turn),
        "can": episodes.and_then(|episodes| episodes.can).map(|can| json!({
            "compact": can.compact, "compact_focus": can.compact_focus,
            "clear": can.clear, "type": can.r#type,
        })),
        "turn": episodes.and_then(|episodes| episodes.turn).map(|turn| {
            use zeno_proto::pane_turn::By;
            let by = match turn.by() {
                By::Typed => "typed", By::Message => "message",
                By::Chore => "chore", By::Unknown | By::Unspecified => "unknown",
            };
            json!({ "number": turn.number, "since_ms": turn.since_ms, "by": by })
        }),
        "work": episodes.and_then(|episodes| episodes.work).map(|work| json!({
            "number": work.number, "since_ms": work.since_ms, "reported": work.reported,
        })),
        "rest": episodes.and_then(|episodes| episodes.rest).map(episode_json),
        "block": episodes.and_then(|episodes| episodes.block).map(episode_json),
        "wait": episodes.and_then(|episodes| episodes.wait.as_ref()).map(|wait| {
            use zeno_proto::pane_wait::{EndsOn, Source};
            let source = match wait.source() {
                Source::Declared => Some("declared"), Source::Screen => Some("screen"),
                Source::Unspecified => None,
            };
            let ends_on = match wait.ends_on() {
                EndsOn::Message => Some("message"), EndsOn::Exit => Some("exit"),
                EndsOn::Unspecified => None,
            };
            json!({
                "number": wait.number, "since_ms": wait.since_ms, "reason": wait.reason,
                "source": source, "ends_on": ends_on, "limit_ms": wait.limit_ms,
                "ran_out": wait.ran_out, "deadline_ms": wait.deadline_ms,
            })
        }),
        "crash": episodes.and_then(|episodes| episodes.crash.as_ref()).map(|crash| json!({
            "number": crash.number, "since_ms": crash.since_ms,
            "exit_status": crash.exit_status, "signal": crash.signal,
            "report_path": crash.report_path, "report_pending": crash.report_pending,
            "harness": crash.harness, "resumes": crash.resumes,
        })),
        "orphan": episodes.and_then(|episodes| episodes.orphan.as_ref()).map(|orphan| json!({
            "number": orphan.number, "since_ms": orphan.since_ms, "parent": orphan.parent,
            "parent_label": orphan.parent_label, "parent_closing": orphan.parent_closing,
            "kept": orphan.kept,
        })),
    }) {
        Value::Object(fields) => fields,
        _ => unreachable!("pane episode fields form an object"),
    }
}

fn episode_json(episode: zeno_proto::PaneEpisode) -> Value {
    json!({ "number": episode.number, "since_ms": episode.since_ms })
}

/// The machines a window is attached to, as `daemons[]`.
fn machines_json(window: &Window, local: &Local) -> Vec<Value> {
    window
        .daemons
        .iter()
        .map(|daemon| {
            let stale = local.stale_copies_on(daemon);
            let copies = (!stale.is_empty()).then(|| {
                stale
                    .iter()
                    .map(|copy| (copy.harness.as_str(), copy.state))
                    .collect::<BTreeMap<_, _>>()
            });
            json!({
                "daemon": daemon.daemon_id,
                "state": daemon.state,
                "detail": daemon.detail,
                "host": daemon.host,
                "socket": daemon.socket,
                "started_by_zeno": daemon.started_by_zeno,
                "panes": daemon.panes,
                "directories": daemon.directories,
                "color": (!daemon.color.is_empty()).then_some(&daemon.color),
                "round_trip_ms": daemon.round_trip_ms,
                "adapter_copies": copies,
            })
        })
        .collect()
}

/// Who wants somebody, in the order `zeno focus --asking` takes them.
fn asking_json(window: &Window) -> Vec<Value> {
    window
        .asking
        .iter()
        .map(|entry| {
            json!({
                "daemon": entry.daemon_id,
                "pane": (!entry.pane_id.is_empty()).then_some(&entry.pane_id),
                "group": (!entry.group.is_empty()).then_some(&entry.group),
                // What the strip titles the card with, so a reader need not look the pane up,
                // which for another window's pane is under `other_windows`; null on a group.
                "callsign": (!entry.callsign.is_empty()).then_some(&entry.callsign),
                "label": (!entry.label.is_empty()).then_some(&entry.label),
                // What a blocked pane says it is blocked on; null for any other entry.
                "subtitle": (!entry.subtitle.is_empty()).then_some(&entry.subtitle),
                "alert": entry.alert,
                "since_ms": entry.since_ms,
                "preview": entry.preview,
            })
        })
        .collect::<Vec<_>>()
}

/// A window as a program reads it: one flat list of panes, each carrying where it sits.
///
/// Flat because that is what filtering wants - "every blocked pane" is one pass here and a nested
/// walk on the wire shape - and each pane names its daemon and its tab so nothing is lost by it.
fn window_json(window: &Window, others: Others, local: &Local) -> Value {
    let keyboard = keyboard_pane(window);
    let states = states(window);
    let places = places(window);

    // Which window holds each of this window's panes: none in a daemon's answer, which lists
    // what the daemon holds rather than what any window shows.
    let this_window = (others == Others::All).then_some(window.name.as_str());

    let mut tabs_out = Vec::new();
    let mut panes = Vec::new();
    let mut conversation = None;
    for tab in tabs(window) {
        let mut described = json!({
            "tab": tab.tab_id,
            // The machines this tab holds panes on. Plural because a tab may span two, which is
            // the whole of what changed here: a script that read `daemon` off a tab was reading
            // a question the tab no longer answers on its own.
            "daemons": tab.daemon_ids,
            "place": tab.place,
            "label": tab.label,
            "given_name": tab.given_name,
            "color": (!tab.color.is_empty()).then_some(&tab.color),
            "on_screen": tab.on_screen,
        });
        if let Value::Object(fields) = &mut described {
            add_zoom(fields, &tab.zoomed_pane_ids, tab.tab_tile_count);
        }
        if let (Some(view), Value::Object(fields)) = (window.view.as_ref(), &mut described)
            && view.tab_id == tab.tab_id
        {
            add_tree(
                fields,
                window.arranged_tree.as_deref().or(view.tree.as_ref()),
                &view.zoomed_pane_id,
            );
            add_zoom(fields, &view.zoomed_pane_ids, view.tab_tile_count);
        }
        tabs_out.push(described);
        for pane in &tab.panes {
            let has_keyboard = keyboard.as_deref() == Some(pane.pane_id.as_str());
            if has_keyboard {
                conversation = pane.conversation().map(conversation_json);
            }
            panes.push(with_pane(json!({
                "pane": pane.pane_id,
                // What to call the pane: `--pane` and `--to` take it, renamed or not. Null only
                // from a daemon that draws none.
                "callsign": (!pane.callsign.is_empty()).then_some(&pane.callsign),
                "window": this_window,
                    "place": pane.place,
                "daemon": pane.daemon_id,
                "tab": tab.tab_id,
                "label": pane.label,
                "subtitle": pane.subtitle,
                "quiet": pane.quiet,
                // The pane that made this one as its helper, so `select(.parent == $ZENO_PANE)`
                // finds an agent's helpers wherever each is held.
                "parent": parent_json(pane),
                "on_screen": pane.on_screen,
                "layout": "tiled",
                "keyboard": has_keyboard,
                // Null rather than zeroes for a pane the window is not drawing, so this and
                // `on_screen` above cannot say different things: a rectangle of no size is a
                // place, and a pane behind a zoom or in a background tab has none.
                "rect": places.get(pane.pane_id.as_str()).copied().map_or(Value::Null, rect_json),
            }), pane, states.get(pane.pane_id.as_str()).copied()));
        }
    }

    // A pane says which tab holds it by name rather than by place, so one read is enough to act
    // on it: `.panes[] | select(.pane == $ZENO_PANE) | .tab` is how a pane finds its own tab,
    // and there is nothing in a pane's environment that says. The place is still in `tabs[]` for
    // anyone who wants it.
    // Named so as not to read as the list `{"windows": [...]}` a caller outside any pane gets:
    // these are the windows other than this one, as this one knows them.
    let mut other_windows: Vec<Value> = window
        .windows
        .iter()
        .filter(|other| others.include(other))
        .map(|other| {
            json!({
                "window": other.name,
                "pid": if other.pid == 0 { Value::Null } else { json!(other.pid) },
                "tabs": other.tabs.iter().map(|tab| unplaced_tab_json(tab, &states, false)).collect::<Vec<Value>>(),
            })
        })
        .collect();
    for pane in window_floating(window) {
        let has_keyboard = keyboard.as_deref() == Some(pane.pane_id.as_str());
        if has_keyboard {
            conversation = pane.conversation().map(conversation_json);
        }
        panes.push(window_float_json(pane, &states, this_window, has_keyboard));
    }
    panes.extend(unplaced_panes(window, others, &states));
    add_layout(window, &mut tabs_out, &mut panes, &mut other_windows);
    // In the shape other windows' tabs take, and for the same reason: nothing here places or
    // draws them.
    let hidden: Vec<Value> =
        hidden_tabs(window).map(|tab| unplaced_tab_json(tab, &states, true)).collect();

    let answer = json!({
        "name": window.name,
        "other_windows": other_windows,
        "hidden": hidden,
        "daemons": machines_json(window, local),
        "keyboard": keyboard,
        // Which tab the window is on, named once rather than found by scanning
        // `tabs[].on_screen`, which says the same thing.
        "showing": showing(window),
        "conversation": conversation,
        "asking": asking_json(window),
        "groups": window.groups.iter().map(|group| json!({
            "daemon": group.daemon_id,
            "group": group.group,
            "unread": group.unread,
            "to_you": group.to_you,
            "partner_pane": group.partner_pane.as_ref().map(|pane| json!({"daemon": pane.daemon_id, "pane": pane.pane_id})),
        })).collect::<Vec<_>>(),
        "tabs": tabs_out,
        "panes": panes,
    });
    with_quick_terminal(answer, window.quick_terminal.as_deref())
}

fn with_quick_terminal(
    mut answer: Value,
    quick: Option<&zeno_proto::QuickTerminalStatus>,
) -> Value {
    if let Some(quick) = quick {
        answer["quick_terminal"] = json!({
            "daemon": quick.daemon_id,
            "pane": quick.pane_id,
            "callsign": quick.callsign,
            "visible": quick.visible,
        });
    }
    answer
}

/// A tab's `layout` and `zoomed`: for the tab on screen always, and under `--layout` for every tab.
///
/// `layout` is the tab's whole tree, every machine's panes in it, unzoomed: it says the shape that
/// put each pane where its `rect` says, and which divider a caller would be moving. Null while no
/// machine has said how the tab is arranged - an ordinary moment, and a different answer from a
/// tab holding no panes. `zoomed` is the pane filling the tab while it is zoomed, the one the
/// keyboard is on there, said because nothing else tells a zoomed tab from one holding a pane
/// alone: the panes a zoom covers list as `on_screen: false`, exactly like a background tab's.
fn add_tree(
    fields: &mut serde_json::Map<String, Value>,
    tree: Option<&zeno_proto::ViewTree>,
    zoomed: &str,
) {
    fields.insert("layout".to_string(), tree.map_or(Value::Null, layout_json));
    let zoomed = if zoomed.is_empty() { Value::Null } else { json!(zoomed) };
    fields.insert("zoomed".to_string(), zoomed);
}

fn add_zoom(fields: &mut serde_json::Map<String, Value>, panes: &[String], tiles: u32) {
    fields.insert("zoomed_pane_ids".into(), json!(panes));
    fields.insert("zoomed_count".into(), json!(panes.len()));
    fields.insert("tab_tile_count".into(), json!(tiles));
}

fn zoom_label(panes: &[String], tiles: u32) -> String {
    styled(&format!("  zoomed ({} of {tiles}) on {}", panes.len(), panes.join(", ")), QUIET)
}

fn rect_json(place: &zeno_proto::PanePlace) -> Value {
    json!({ "x": place.x, "y": place.y, "width": place.width, "height": place.height })
}

/// What `--layout` adds to `tabs[]` and `panes[]`: every tab's tree, and each pane's frame and
/// size. Only when the layout was asked for, and absent rather than null otherwise, so a size
/// nobody asked for is never read as a size nobody knows.
///
/// The other windows' panes get a frame and a size too, a closed window's included. A frame is a
/// place in the pane's own tab, so it means the same whichever window holds that tab.
fn add_layout(window: &Window, tabs: &mut [Value], panes: &mut [Value], others: &mut [Value]) {
    if window.layouts.is_empty() {
        return;
    }
    let layouts: BTreeMap<&str, &zeno_proto::TabLayout> =
        window.layouts.iter().map(|layout| (layout.tab_id.as_str(), layout)).collect();
    let frames: BTreeMap<&str, &zeno_proto::PanePlace> = window
        .layouts
        .iter()
        .flat_map(|layout| &layout.places)
        .map(|place| (place.pane_id.as_str(), place))
        .collect();
    let grids = grids(window);
    let size = |pane: &mut Value| {
        let Value::Object(fields) = pane else { return };
        let name = fields.get("pane").and_then(Value::as_str).unwrap_or_default().to_string();
        // Where it sits in its tab's arrangement, shown or not, in `rect`'s terms.
        let frame = frames.get(name.as_str()).copied().map_or(Value::Null, rect_json);
        // Null when its daemon could not say, which is not the same as no size.
        let cells = grids
            .get(name.as_str())
            .map_or(Value::Null, |grid| json!({ "cols": grid.cols, "rows": grid.rows }));
        fields.insert("frame".to_string(), frame);
        fields.insert("cells".to_string(), cells);
    };
    for tab in tabs.iter_mut() {
        let Value::Object(fields) = tab else { continue };
        let Some(layout) =
            fields.get("tab").and_then(Value::as_str).and_then(|name| layouts.get(name))
        else {
            continue;
        };
        add_tree(fields, layout.tree.as_ref(), &layout.zoomed_pane_id);
        add_zoom(fields, &layout.zoomed_pane_ids, layout.tab_tile_count);
    }
    panes.iter_mut().for_each(size);
    for other in others.iter_mut() {
        for tab in other["tabs"].as_array_mut().into_iter().flatten() {
            tab["panes"].as_array_mut().into_iter().flatten().for_each(size);
        }
    }
}

/// Where each pane on screen sits, by pane.
///
/// Keyed by pane alone, like [`states`] and for the same reason: a pane name is Zeno's own and
/// unique across every machine the window is showing.
fn places(window: &Window) -> BTreeMap<&str, &zeno_proto::PanePlace> {
    window.places.iter().map(|place| (place.pane_id.as_str(), place)).collect()
}

/// Which tab the window is showing, or null when it is showing none.
fn showing(window: &Window) -> Option<&str> {
    let tab = window.view.as_ref()?.tab_id.as_str();
    (!tab.is_empty()).then_some(tab)
}

/// One node of a tab's tree, and everything under it.
fn layout_json(node: &zeno_proto::ViewTree) -> Value {
    match node.node.as_ref() {
        Some(zeno_proto::view_tree::Node::Pane(leaf)) => json!({
            "pane": leaf.pane.as_ref().map(|pane| pane.pane_id.as_str()).unwrap_or_default(),
            // The machine running it. A tab can hold panes on several, in any arrangement.
            "daemon": leaf.daemon_id,
        }),
        // A pane whose machine the window cannot reach yet, kept in its place.
        Some(zeno_proto::view_tree::Node::Unreachable(leaf)) => json!({
            "pane": leaf.pane_id,
            "daemon": leaf.daemon_id,
            "unreachable": true,
        }),
        Some(zeno_proto::view_tree::Node::Split(split)) => json!({
            // `columns` puts its children side by side and `rows` stacks them, so a row of
            // panes is a `columns` split. Zeno's own spelling rather than a backend's, which
            // says which way a split was made rather than how to lay two children out.
            "axis": split.axis,
            "ratio": split.ratio,
            "first": split.first.as_deref().map_or(Value::Null, layout_json),
            "second": split.second.as_deref().map_or(Value::Null, layout_json),
        }),
        // A node the app sent with neither half set. Nothing builds one, so this is a schema
        // this CLI is too old to read - said rather than silently rendered as a leaf.
        None => Value::Null,
    }
}

/// Which pane this window's keyboard is on.
fn keyboard_pane(window: &Window) -> Option<String> {
    Some(window.view.as_ref()?.keyboard_pane_id.clone()).filter(|pane| !pane.is_empty())
}

/// What each pane's agent is doing and since when, by pane.
///
/// Keyed by pane alone even though the messages carry a daemon too: a pane name is Zeno's own and
/// unique across every machine in the window, which is the whole reason a caller can address one
/// without knowing where it lives.
fn states(window: &Window) -> BTreeMap<&str, &zeno_proto::PaneStateChanged> {
    window.panes.iter().map(|pane| (pane.pane_id.as_str(), pane)).collect()
}

/// The daemons on this machine, for somebody deciding which of them to end.
///
/// Every row carries what it holds and how to end it, because those are the two things the
/// decision needs and neither is recoverable from a process list. A count is not enough: of
/// twenty daemons on one machine, nineteen held nothing and one held somebody's live agent.
///
/// Nothing here sorts by age or suggests a candidate. Age is exactly what picked the wrong
/// process on that machine, and a tool that nominated one to kill would be a reaper with extra
/// steps.
fn daemons_text(daemons: &zeno_proto::Daemons, local: &Local) -> String {
    if !daemons.remembered {
        return "Zeno has nowhere to write down the daemons it starts, so there is no record \
                to read. This says nothing about what is running on this machine."
            .to_string();
    }
    if daemons.daemons.is_empty() {
        return "Zeno has started no daemon on this machine that it still has a record of."
            .to_string();
    }

    let mut lines = Vec::new();
    if daemons.answered_without_window {
        lines.push(
            "No window answered, so this is every daemon recorded on this machine, dialed from \
             here. It cannot say which of them a window is using."
                .to_string(),
        );
        lines.push(String::new());
    }
    for daemon in &daemons.daemons {
        let here = if daemon.attached_here { " · this window" } else { "" };
        lines.push(format!("{}{}{}{here}", NAME.render(), described(daemon), NAME.render_reset()));
        lines.push(format!("  {}{}{}", QUIET.render(), daemon.socket, QUIET.render_reset()));
        if let Some(app) = local.gone_apps.get(&daemon.socket) {
            lines.push(format!(
                "  {}macOS may refuse its panes external drives and protected folders, with no \
                 prompt: {}, which started it, is gone. Quitting its Zeno and opening it again asks \
                 this daemon to hand its panes to a new one, which ends nothing. A daemon newer \
                 than that Zeno is not asked.{}",
                QUIET.render(),
                app.display(),
                QUIET.render_reset()
            ));
        }
        // A herdr daemon holds no lock file of zeno-daemon's, so the line below does not
        // reach it; its listener is the process to end.
        if daemon.state == "herdr" {
            lines.push(format!(
                "  {}End it, and every pane it holds, with: kill $(lsof -t {}){}",
                QUIET.render(),
                shell_word(&daemon.socket),
                QUIET.render_reset()
            ));
        }
    }
    lines.push(String::new());
    if daemons.daemons.iter().any(|daemon| !daemon.holdings_unknown.is_empty()) {
        lines.push(format!(
            "{}An unknown count is not zero: that daemon may hold live agents. Ask it again, or \
             read `zeno window --no-window`, before ending it.{}",
            QUIET.render(),
            QUIET.render_reset()
        ));
    }
    lines.push(format!(
        "{}End one with: kill $(lsof -t <socket>.lock){}",
        QUIET.render(),
        QUIET.render_reset()
    ));
    lines.join("\n")
}

/// One daemon as a headline: what state it is in, and what it holds if it would say.
fn described(daemon: &zeno_proto::KnownDaemon) -> String {
    // Empty from a window older than this CLI, which had no version to give.
    let version =
        if daemon.version.is_empty() { String::new() } else { format!(" · {}", daemon.version) };
    match daemon.state.as_str() {
        "answering" if !daemon.holdings_unknown.is_empty() => format!(
            "answering{version} · holds an unknown number of panes: {}",
            daemon.holdings_unknown
        ),
        "answering" if daemon.panes == 0 => format!("answering{version} · holding nothing"),
        "answering" => {
            let panes = if daemon.panes == 1 { "pane" } else { "panes" };
            format!(
                "answering{version} · {} {panes}{}",
                daemon.panes,
                if daemon.directories.is_empty() {
                    String::new()
                } else {
                    format!(" in {}", daemon.directories.join(", "))
                }
            )
        }
        // Both of the not-answering cases say what to conclude, because the conclusions differ
        // and neither is obvious from the word alone.
        "silent" => "silent · its socket file is there and nothing answers on it, so this daemon \
                     has ended and left the file behind"
            .to_string(),
        "gone" => "gone · no socket file left, so it either ended or is running with its socket \
                   path deleted out from under it, and nothing here can tell those apart"
            .to_string(),
        "herdr" => "herdr · started by a Zeno from before it had a daemon of its own, and \
                    still running: its panes go on, and no window of this Zeno can show them"
            .to_string(),
        other => format!("{other} · a state this zeno does not know, so the window is newer"),
    }
}

fn daemons_json(daemons: &zeno_proto::Daemons, local: &Local) -> Value {
    json!({
        "remembered": daemons.remembered,
        "answered_without_window": daemons.answered_without_window,
        "daemons": daemons
            .daemons
            .iter()
            .map(|daemon| {
                // Null rather than zero for a count that was never learned, so a script testing
                // `panes == 0` before ending a daemon fails safe instead of passing.
                let unknown = !daemon.holdings_unknown.is_empty();
                let mut row = json!({
                    "socket": daemon.socket,
                    "started": daemon.started,
                    "state": daemon.state,
                    "panes": if unknown { Value::Null } else { json!(daemon.panes) },
                    "directories": if unknown { Value::Null } else { json!(daemon.directories) },
                    "holdings_unknown": if unknown { json!(daemon.holdings_unknown) } else { Value::Null },
                    "attached_here": if daemons.answered_without_window {
                        Value::Null
                    } else {
                        json!(daemon.attached_here)
                    },
                    "version": daemon.version,
                });
                if let Some(app) = local.gone_apps.get(&daemon.socket) {
                    row["gone_app"] = json!(app.to_string_lossy());
                }
                row
            })
            .collect::<Vec<Value>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        Local, Others, QUIET, agent_notes, agent_style, closed_panes, daemons_json, daemons_text,
        held_for, pane_state, window_json, window_text, windows, with_pane,
    };
    use anstyle::{AnsiColor, Color, Style};

    const TERMINAL_KIND: Option<zeno_proto::roster_pane::Kind> =
        Some(zeno_proto::roster_pane::Kind::Terminal(zeno_proto::Terminal {}));

    /// A wake held at an agent's prompt is said on its row, as `msg who` says it, and only while
    /// its daemon can be reached.
    #[test]
    fn a_wake_held_at_a_prompt_is_said_on_the_row() {
        use zeno_proto::PaneStateChanged;
        let held = PaneStateChanged {
            state: "idle".to_string(),
            wake_held: Some("its prompt holds something typed and not sent".to_string()),
            ..PaneStateChanged::default()
        };
        let notes = agent_notes(&held);
        assert!(
            notes.contains(&"(a wake waits: its prompt holds something typed and not sent)".into()),
            "{notes:?}"
        );
        let away = PaneStateChanged { state: "unreachable".to_string(), ..held };
        assert!(agent_notes(&away).is_empty());
    }

    /// A helper that closed with its parent is passed over by a reopen naming no pane, so the list
    /// says which entries closed that way, by the parent's callsign where it is known.
    #[test]
    fn reopen_list_marks_a_pane_that_closed_with_its_parent() {
        let minute_ms: u64 = 60_000;
        let closed = |callsign: &str, with_parent: bool, parent: &str| zeno_proto::ClosedPane {
            pane_id: format!("{callsign}-id"),
            callsign: callsign.to_string(),
            cwd: "/src".to_string(),
            closed_at_ms: minute_ms,
            until_ms: 60 * minute_ms,
            closed_with_parent: with_parent,
            parent_callsign: parent.to_string(),
            ..zeno_proto::ClosedPane::default()
        };
        let list = zeno_proto::ClosedPanes {
            panes: vec![
                closed("heron", true, "otter"),
                closed("wren", true, ""),
                closed("otter", false, ""),
                closed("finch", false, "otter"),
            ],
        };
        let now_ms = i64::try_from(3 * minute_ms).unwrap();
        let text = unstyled(&closed_panes(&list, now_ms, false));
        let rows: Vec<&str> = text.lines().collect();
        assert!(rows[0].contains("closed with otter 2m ago"), "{text}");
        assert!(rows[1].contains("closed with its parent 2m ago"), "{text}");
        assert!(rows[2].contains("  closed 2m ago"), "{text}");
        assert!(
            rows[3].contains("  closed 2m ago"),
            "a helper closed by hand is not marked: {text}"
        );

        let json: serde_json::Value =
            serde_json::from_str(&closed_panes(&list, now_ms, true)).unwrap();
        let entries = json["closed"].as_array().unwrap();
        assert_eq!(entries[0]["closed_with_parent"], true);
        assert_eq!(entries[0]["parent"], "otter");
        assert_eq!(entries[1]["parent"], serde_json::Value::Null);
        assert_eq!(entries[2]["closed_with_parent"], false);
        assert_eq!(entries[3]["parent"], "otter");
    }

    #[test]
    fn window_lists_a_pane_that_holds_something_unknown() {
        use serde_json::{Value, json};

        let pane = zeno_proto::RosterPane { pane_id: "p1".into(), ..Default::default() };
        let row = with_pane(json!({"pane": "p1"}), &pane, None);
        assert_eq!(row["pane"], "p1");
        assert_eq!(row.get("content"), Some(&Value::Null));
        assert_eq!(row.get("type"), Some(&Value::Null));
        assert_eq!(pane_state(Some(&pane), None), "unknown");
    }

    #[test]
    fn a_pane_of_rows_is_listed_as_rows_where_a_state_would_be() {
        let kind = Some(zeno_proto::roster_pane::Kind::Rows(zeno_proto::Rows {}));
        let mut pane = zeno_proto::RosterPane { pane_id: "p1".into(), kind, ..Default::default() };
        assert_eq!(pane_state(Some(&pane), None), "rows");
        let title = |pane: &_| with_pane(serde_json::json!({}), pane, None)["type_title"].clone();
        assert!(title(&pane).is_null());
        pane.type_title = "Files".into();
        assert_eq!(title(&pane), "Files");
    }

    #[test]
    fn a_pane_floating_over_the_window_is_listed_with_where_it_floats() {
        use zeno_proto::{FloatPlacement, RosterChanged, RosterPane, Window};

        let pane = RosterPane {
            daemon_id: "local".to_string(),
            pane_id: "p1".to_string(),
            callsign: "otter".to_string(),
            floating: Some(FloatPlacement { minimized: true, ..FloatPlacement::default() }),
            ..RosterPane::default()
        };
        let roster = RosterChanged { window_floating: vec![pane], ..RosterChanged::default() };
        let window = Window { roster: Some(roster), ..Window::default() };

        let json = window_json(&window, Others::None, &Local::default());
        let row = &json["panes"][0];
        assert_eq!(row["pane"], "p1", "{json}");
        assert_eq!(row["layout"], "window_float", "{json}");
        assert_eq!(row["floating"]["minimized"], true, "{json}");
        assert!(row["tab"].is_null() && json["hidden"].as_array().unwrap().is_empty(), "{json}");

        let text = window_text(&window, 0, Others::None, false, &Local::default());
        let heading = text.lines().position(|line| line.contains("floating over the window"));
        let listed = heading.and_then(|at| text.lines().nth(at + 1));
        assert!(listed.is_some_and(|line| line.contains("otter")), "{text}");
    }

    #[test]
    fn quick_terminal_has_its_own_window_entry() {
        use serde_json::json;
        use zeno_proto::Window;

        let quick = zeno_proto::QuickTerminalStatus {
            daemon_id: "local".to_string(),
            pane_id: "p1".to_string(),
            callsign: "otter".to_string(),
            visible: false,
        };
        let window = Window { quick_terminal: Some(Box::new(quick)), ..Window::default() };
        let json = window_json(&window, Others::None, &Local::default());
        assert_eq!(
            json["quick_terminal"],
            json!({ "daemon": "local", "pane": "p1", "callsign": "otter", "visible": false }),
        );
        assert_eq!(json["tabs"], json!([]));
        let text = window_text(&window, 0, Others::None, false, &Local::default());
        assert_eq!(text, "Quick Terminal  otter (p1) on local  hidden");
    }

    #[test]
    fn window_json_names_a_groups_partner_on_its_own_daemon() {
        use zeno_proto::{MessageGroup, MessageGroupPane, Window};
        let window = Window {
            groups: vec![MessageGroup {
                daemon_id: "home".into(),
                group: "g".into(),
                partner_pane: Some(MessageGroupPane {
                    daemon_id: "far".into(),
                    pane_id: "p2".into(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        assert_eq!(json["groups"][0]["daemon"], "home");
        assert_eq!(json["groups"][0]["partner_pane"]["daemon"], "far");
        assert_eq!(json["groups"][0]["partner_pane"]["pane"], "p2");
    }

    #[test]
    fn window_json_uses_the_focused_panes_home_before_and_after_a_route_change() {
        use zeno_proto::{
            ConversationTarget, RosterChanged, RosterPane, RosterTab, ViewChanged, Window,
        };
        let mut window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    panes: vec![RosterPane {
                        pane_id: "p1".into(),
                        kind: Some(zeno_proto::roster_pane::Kind::Conversation(
                            ConversationTarget { daemon: "dhome".into(), group: "review".into() },
                        )),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        for route in ["", "local", "replica"] {
            window.view = Some(Box::new(ViewChanged {
                keyboard_pane_id: "p1".into(),
                conversation_daemon_id: route.into(),
                conversation_group: "review".into(),
                ..Default::default()
            }));
            let row = window_json(&window, Others::All, &Local::default());
            assert_eq!(row["conversation"], row["panes"][0]["conversation"], "route {route:?}");
            assert_eq!(row["conversation"]["daemon"], "dhome");
        }
        window.view = None;
        let row = window_json(&window, Others::All, &Local::default());
        assert!(row["conversation"].is_null());
    }

    #[test]
    fn window_json_keeps_the_asking_order_and_identity() {
        use zeno_proto::{AskingEntry, Window};
        let window = Window {
            asking: vec![
                AskingEntry {
                    daemon_id: "local".into(),
                    pane_id: "p1".into(),
                    callsign: "otter".into(),
                    label: "otter · zeno".into(),
                    subtitle: "Run cargo test?".into(),
                    alert: "blocked".into(),
                    since_ms: 10,
                    ..Default::default()
                },
                AskingEntry {
                    daemon_id: "remote".into(),
                    group: "g".into(),
                    alert: "message".into(),
                    since_ms: 20,
                    preview: "hello".into(),
                    ..Default::default()
                },
            ],
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        assert_eq!(json["asking"][0]["pane"], "p1");
        assert_eq!(json["asking"][0]["group"], serde_json::Value::Null);
        assert_eq!(json["asking"][0]["callsign"], "otter");
        assert_eq!(json["asking"][0]["label"], "otter · zeno");
        assert_eq!(json["asking"][0]["subtitle"], "Run cargo test?");
        assert_eq!(json["asking"][1]["callsign"], serde_json::Value::Null);
        assert_eq!(json["asking"][1]["label"], serde_json::Value::Null);
        assert_eq!(json["asking"][1]["subtitle"], serde_json::Value::Null);
        assert_eq!(json["asking"][1]["group"], "g");
        assert_eq!(json["asking"][1]["preview"], "hello");
        assert_eq!(json["asking"][1]["since_ms"], 20);
    }

    /// A `pane new` nobody answered names the pane it may have made as a field, so a `--json`
    /// caller finds it without reading the sentence; any other unanswered request has none.
    #[test]
    fn an_unanswered_request_that_makes_a_pane_carries_its_name() {
        use zeno_proto::{Response, Unanswered, response};
        let unanswered = |pane: &str| Response {
            payload: Some(response::Payload::Unanswered(Unanswered {
                reason: "the daemon did not answer".to_string(),
                pane_id: pane.to_string(),
            })),
        };
        match super::answer(&unanswered("p1w3r07bsd"), true) {
            Err(crate::Trouble::MayHaveMade { pane, .. }) => assert_eq!(pane, "p1w3r07bsd"),
            other => panic!("answered {other:?}"),
        }
        assert!(matches!(super::answer(&unanswered(""), true), Err(crate::Trouble::Unanswered(_))));
    }

    /// An app that would not say what it holds is still a row with every key the others have,
    /// so a filter over `.windows[]` reads it without a special case.
    #[test]
    fn an_app_that_would_not_answer_lists_every_key() {
        let answers = vec![(
            "/s/command-1.sock".to_string(),
            Err(crate::Trouble::Unreachable("nothing answered".to_string())),
        )];
        let listed: serde_json::Value =
            serde_json::from_str(&windows(&answers, None, false, true)).expect("JSON");
        let row = &listed["windows"][0];
        for key in ["window", "open", "here", "socket", "unreadable"] {
            assert!(row.get(key).is_some(), "the row has no {key}: {row}");
        }
    }

    fn hue(color: AnsiColor) -> Style {
        Style::new().fg_color(Some(Color::Ansi(color)))
    }

    /// A herdr daemon an older Zeno left running is named for what it is, with the way to end
    /// it: zeno-daemon's `.lock` line cannot reach it, and nothing else would say what it holds.
    #[test]
    fn a_herdr_daemon_from_before_is_named_with_how_to_end_it() {
        let daemon = |socket: &str, state: &str| zeno_proto::KnownDaemon {
            socket: socket.to_string(),
            state: state.to_string(),
            ..zeno_proto::KnownDaemon::default()
        };
        let text = daemons_text(
            &zeno_proto::Daemons {
                remembered: true,
                answered_without_window: false,
                daemons: vec![
                    daemon("/home/a/.config/herdr/sessions/zeno/herdr.sock", "herdr"),
                    daemon("/home/a/.zeno/daemon/i1.sock", "answering"),
                ],
            },
            &Local::default(),
        );
        assert!(text.contains("herdr · started by a Zeno from before"), "{text}");
        assert!(
            text.contains("kill $(lsof -t /home/a/.config/herdr/sessions/zeno/herdr.sock)"),
            "{text}"
        );
        assert!(!text.contains("lsof -t /home/a/.zeno/daemon/i1.sock)"), "{text}");
    }

    /// An answering daemon says which build it is, since that decides whether a newer Zeno
    /// takes its panes over; a window too old to say leaves the headline as it was.
    #[test]
    fn an_answering_daemon_says_its_version_when_the_window_knows_it() {
        let daemon = |socket: &str, version: &str| zeno_proto::KnownDaemon {
            socket: socket.to_string(),
            state: "answering".to_string(),
            panes: 2,
            version: version.to_string(),
            ..zeno_proto::KnownDaemon::default()
        };
        let text = daemons_text(
            &zeno_proto::Daemons {
                remembered: true,
                answered_without_window: false,
                daemons: vec![
                    daemon("/home/a/.zeno/daemon/release.sock", "0.17.1-dev"),
                    daemon("/home/a/.zeno/daemon/dev-0a1b2c3d4e5f.sock", ""),
                ],
            },
            &Local::default(),
        );
        assert!(text.contains("answering · 0.17.1-dev · 2 panes"), "{text}");
        assert!(text.contains("answering · 2 panes"), "{text}");
    }

    fn unreadable_daemon() -> zeno_proto::KnownDaemon {
        zeno_proto::KnownDaemon {
            socket: "/home/a/.zeno/daemon/release.sock".to_string(),
            state: "answering".to_string(),
            holdings_unknown: "no snapshot within 5 s".to_string(),
            ..zeno_proto::KnownDaemon::default()
        }
    }

    /// An answering daemon that could not be asked what it holds is not one that holds nothing,
    /// and the row says so in words, with a warning under the list.
    #[test]
    fn a_daemon_whose_holding_could_not_be_read_is_not_said_to_hold_nothing() {
        let text = daemons_text(
            &zeno_proto::Daemons {
                remembered: true,
                daemons: vec![unreadable_daemon()],
                ..zeno_proto::Daemons::default()
            },
            &Local::default(),
        );
        assert!(
            text.contains("holds an unknown number of panes: no snapshot within 5 s"),
            "{text}"
        );
        assert!(!text.contains("holding nothing"), "{text}");
        assert!(text.contains("An unknown count is not zero"), "{text}");
    }

    /// `--json` says null where a script would otherwise read zero, so `panes == 0` is false for
    /// a daemon nobody could count.
    #[test]
    fn json_says_null_for_a_holding_that_was_not_learned() {
        let known = zeno_proto::KnownDaemon {
            socket: "/s/known.sock".to_string(),
            state: "answering".to_string(),
            panes: 0,
            attached_here: true,
            ..zeno_proto::KnownDaemon::default()
        };
        let json = daemons_json(
            &zeno_proto::Daemons {
                remembered: true,
                daemons: vec![unreadable_daemon(), known],
                ..zeno_proto::Daemons::default()
            },
            &Local::default(),
        );
        let unreadable = &json["daemons"][0];
        assert!(unreadable["panes"].is_null(), "{json}");
        assert!(unreadable["directories"].is_null(), "{json}");
        assert_eq!(unreadable["holdings_unknown"], "no snapshot within 5 s");
        let known = &json["daemons"][1];
        assert_eq!(known["panes"], 0);
        assert!(known["holdings_unknown"].is_null(), "{json}");
        assert_eq!(known["attached_here"], true);
        assert_eq!(json["answered_without_window"], false);
    }

    #[test]
    fn daemon_json_names_only_the_apps_that_are_gone() {
        let gone = "/Applications/Old Zeno.app";
        let daemon = |socket: &str| zeno_proto::KnownDaemon {
            socket: socket.to_string(),
            state: "answering".to_string(),
            ..Default::default()
        };
        let answer = zeno_proto::Response {
            payload: Some(zeno_proto::response::Payload::Daemons(zeno_proto::Daemons {
                daemons: vec![daemon("/s/gone.sock"), daemon("/s/live.sock")],
                ..Default::default()
            })),
        };
        let local =
            Local { gone_apps: [("/s/gone.sock".into(), gone.into())].into(), ..Local::default() };
        let json = super::answer_on(&answer, true, &local).expect("daemon list");
        let json: serde_json::Value = serde_json::from_str(&json).expect("daemon list JSON");
        assert_eq!(json["daemons"][0]["gone_app"], gone);
        assert!(json["daemons"][1].get("gone_app").is_none(), "{json}");
    }

    /// With no window to ask, which daemons a window uses is unknown, and the output says it is
    /// reading the records alone instead of printing a `false` that means "not this window".
    #[test]
    fn an_answer_without_a_window_does_not_claim_to_know_what_a_window_uses() {
        let daemons = zeno_proto::Daemons {
            remembered: true,
            answered_without_window: true,
            daemons: vec![zeno_proto::KnownDaemon {
                socket: "/s/a.sock".to_string(),
                state: "answering".to_string(),
                panes: 1,
                ..zeno_proto::KnownDaemon::default()
            }],
        };
        let text = daemons_text(&daemons, &Local::default());
        assert!(text.starts_with("No window answered"), "{text}");
        assert!(!text.contains("this window"), "{text}");
        let json = daemons_json(&daemons, &Local::default());
        assert_eq!(json["answered_without_window"], true);
        assert!(json["daemons"][0]["attached_here"].is_null(), "{json}");
    }

    /// The line is there to be pasted, and a home directory can have a space in it.
    #[test]
    fn the_way_to_end_a_herdr_daemon_pastes_whatever_its_path() {
        let text = daemons_text(
            &zeno_proto::Daemons {
                remembered: true,
                answered_without_window: false,
                daemons: vec![zeno_proto::KnownDaemon {
                    socket: "/Users/Jo Smith/.config/herdr/herdr.sock".to_string(),
                    state: "herdr".to_string(),
                    ..zeno_proto::KnownDaemon::default()
                }],
            },
            &Local::default(),
        );
        assert!(
            text.contains("kill $(lsof -t '/Users/Jo Smith/.config/herdr/herdr.sock')"),
            "{text}"
        );
    }

    /// The window decides the legend and nothing checks the two across the language line, so this
    /// is the tripwire. A failure here means `zeno window` and the window itself contradict each
    /// other about what the product's own vocabulary looks like, which is how somebody learns to
    /// stop trusting the colours. Move `Sources/ZenoMac/PaneChrome.swift` and
    /// `docs/architecture.md` with it, or move it back.
    #[test]
    fn the_legend_matches_the_window() {
        assert_eq!(agent_style("working"), hue(AnsiColor::Cyan), "the window paints working cyan");
        assert_eq!(
            agent_style("blocked"),
            hue(AnsiColor::Yellow),
            "the window paints blocked orange, and yellow is the nearest of the sixteen"
        );
        assert_eq!(agent_style("done"), hue(AnsiColor::Green), "the window paints done green");
        assert_eq!(agent_style("stuck"), hue(AnsiColor::Magenta), "the window paints stuck purple");
    }

    /// An adapter that could report and does not is a note on the pane's row; one with nothing to
    /// say yet is no note, and null in `--json`.
    #[test]
    fn a_silent_adapter_is_noted_and_an_unsaid_one_is_not() {
        use zeno_proto::{PaneStateChanged, RosterChanged, RosterPane, RosterTab, Window};
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    panes: ["p1", "p2"]
                        .map(|pane| RosterPane {
                            pane_id: pane.to_string(),
                            kind: TERMINAL_KIND,
                            ..RosterPane::default()
                        })
                        .to_vec(),
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            panes: [("p1", "silent"), ("p2", "")]
                .map(|(pane, adapter)| PaneStateChanged {
                    pane_id: pane.to_string(),
                    state: "idle".to_string(),
                    adapter: adapter.to_string(),
                    ..PaneStateChanged::default()
                })
                .to_vec(),
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        assert_eq!(json["panes"][0]["adapter"], "silent", "{json}");
        assert!(json["panes"][1]["adapter"].is_null(), "{json}");
        let text = window_text(&window, 0, Others::All, false, &Local::default());
        let row = |pane: &str| text.lines().find(|line| line.contains(pane)).unwrap_or_default();
        assert!(row("p1").contains("(adapter not reporting)"), "{text}");
        assert!(!row("p2").contains("adapter"), "{text}");
    }

    /// Codex's older adapter is said on the block of the machine the CLI is on, and on no other:
    /// a window can hold a devenv whose `~/.codex` this CLI never looked at.
    #[test]
    fn a_stale_codex_adapter_is_noted_on_the_machine_it_is_on() {
        use zeno_proto::{Machine, Window};
        let machine = |daemon: &str, host: &str, socket: &str| Machine {
            daemon_id: daemon.to_string(),
            host: host.to_string(),
            socket: socket.to_string(),
            state: "connected".to_string(),
            ..Machine::default()
        };
        let window = Window {
            daemons: vec![
                machine("local", "", "/home/me/.zeno/daemon/release.sock"),
                machine("devenv", "devenv", "/home/me/.zeno/state/forward-1.sock"),
            ],
            ..Window::default()
        };
        let stale = Local {
            daemon_socket: Some("/home/me/.zeno/daemon/release.sock".to_string()),
            stale_adapter_copies: vec![crate::harness::copies::Stale {
                harness: "codex".to_string(),
                warning: "Codex's copy of Zeno's adapter differs from this Zeno's: zeno \
                          harness refresh codex"
                    .to_string(),
                state: "differs",
            }],
            ..Local::default()
        };
        let blocks = |local: &Local| -> Vec<String> {
            let text = window_text(&window, 0, Others::All, false, local);
            text.split("\n\n").map(str::to_string).collect()
        };
        let note = "Codex's copy of Zeno's adapter differs from this Zeno's: zeno harness \
                    refresh codex";
        let stale_blocks = blocks(&stale);
        assert!(stale_blocks[0].contains(note), "{stale_blocks:?}");
        assert!(!stale_blocks[1].contains("Codex"), "{stale_blocks:?}");
        for quiet in [
            Local::default(),
            Local { stale_adapter_copies: Vec::new(), ..stale.clone() },
            Local { daemon_socket: None, ..stale.clone() },
        ] {
            assert!(!window_text(&window, 0, Others::All, false, &quiet).contains("Codex"));
        }

        let json = window_json(&window, Others::All, &stale);
        assert_eq!(json["daemons"][0]["adapter_copies"]["codex"], "differs", "{json}");
        assert!(json["daemons"][1]["adapter_copies"].is_null(), "{json}");
        let quiet = window_json(&window, Others::All, &Local::default());
        assert!(quiet["daemons"][0]["adapter_copies"].is_null(), "{quiet}");
    }

    #[test]
    fn a_timed_machine_says_how_long_it_took_to_answer_and_no_other_does() {
        use zeno_proto::{Machine, Window};
        let machine = |daemon: &str, round_trip_ms| Machine {
            daemon_id: daemon.to_string(),
            state: "connected".to_string(),
            round_trip_ms,
            ..Machine::default()
        };
        let window = Window {
            daemons: vec![machine("local", None), machine("devenv", Some(24))],
            ..Window::default()
        };
        let text = window_text(&window, 0, Others::All, false, &Local::default());
        let blocks: Vec<&str> = text.split("\n\n").collect();
        assert!(!blocks[0].contains("answered in"), "{blocks:?}");
        assert!(blocks[1].contains("no panes · answered in 24 ms"), "{blocks:?}");

        let json = window_json(&window, Others::All, &Local::default());
        assert!(json["daemons"][0]["round_trip_ms"].is_null(), "{json}");
        assert_eq!(json["daemons"][1]["round_trip_ms"], 24, "{json}");
    }

    /// A plugin a daemon reports failed, stopped or degraded is a line under that daemon, naming
    /// it and what stopped (`docs/lua-plugins.md`, section 7.4).
    #[test]
    fn a_troubled_plugin_is_said_under_the_daemon_that_runs_it() {
        use zeno_proto::{Machine, Window};
        let machine = |daemon: &str, socket: &str| Machine {
            daemon_id: daemon.to_string(),
            socket: socket.to_string(),
            state: "connected".to_string(),
            ..Machine::default()
        };
        let window = Window {
            daemons: vec![machine("local", "/a.sock"), machine("devenv", "/b.sock")],
            ..Window::default()
        };
        let local = Local {
            troubled_plugins: std::collections::BTreeMap::from([(
                "/b.sock".to_string(),
                vec![super::TroubledPlugin {
                    name: "compaction".to_string(),
                    health: "degraded".to_string(),
                    problem: "on(\"pane.context\") failed 5 times and was stopped".to_string(),
                    built_in: true,
                }],
            )]),
            ..Local::default()
        };
        let text = window_text(&window, 0, Others::All, false, &local);
        let blocks: Vec<&str> = text.split("\n\n").collect();
        assert!(!blocks[0].contains("compaction"), "{blocks:?}");
        assert!(
            blocks[1].contains("plugin compaction degraded: on(\"pane.context\") failed 5 times"),
            "{blocks:?}"
        );
    }

    /// With two apps answering, each answer is listed whole, and the stale adapter is still said
    /// on this machine's block in whichever answer holds it.
    #[test]
    fn a_stale_codex_adapter_is_noted_when_two_apps_answer() {
        use zeno_proto::{Machine, Window, response};
        let app = |name: &str| {
            Ok(zeno_proto::Response {
                payload: Some(response::Payload::Window(Window {
                    name: name.to_string(),
                    daemons: vec![Machine {
                        daemon_id: "local".to_string(),
                        socket: "/home/me/.zeno/daemon/release.sock".to_string(),
                        state: "connected".to_string(),
                        ..Machine::default()
                    }],
                    ..Window::default()
                })),
            })
        };
        let answered =
            [("/a.sock".to_string(), app("window-1")), ("/b.sock".to_string(), app("window-1"))];
        let stale = Local {
            daemon_socket: Some("/home/me/.zeno/daemon/release.sock".to_string()),
            stale_adapter_copies: vec![crate::harness::copies::Stale {
                harness: "codex".to_string(),
                warning: "Codex's copy of Zeno's adapter differs from this Zeno's: zeno \
                          harness refresh codex"
                    .to_string(),
                state: "differs",
            }],
            ..Local::default()
        };
        let text = super::answers(&answered, false, &stale);
        assert_eq!(text.matches("Codex's copy of Zeno's adapter differs").count(), 2, "{text}");
        let json: serde_json::Value =
            serde_json::from_str(&super::answers(&answered, true, &stale)).unwrap();
        assert_eq!(
            json["windows"][0]["daemons"][0]["adapter_copies"]["codex"], "differs",
            "{json}"
        );
        assert!(!super::answers(&answered, false, &Local::default()).contains("Codex"));
    }

    /// A program that stopped reading is a note on its row, naming it and what it left, and an
    /// object in `--json`; a pane whose program reads has neither.
    #[test]
    fn a_program_that_stopped_reading_is_noted() {
        use zeno_proto::{
            PaneStateChanged, RosterChanged, RosterPane, RosterTab, UnreadInput, Window,
        };
        let unread = UnreadInput {
            number: 1,
            bytes: 2817,
            since_ms: 1_700_000_000_000,
            program: "codex".to_string(),
            pid: 4242,
        };
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    panes: ["p1", "p2"]
                        .map(|pane| RosterPane {
                            pane_id: pane.to_string(),
                            kind: TERMINAL_KIND,
                            ..RosterPane::default()
                        })
                        .to_vec(),
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            panes: vec![
                PaneStateChanged {
                    pane_id: "p1".to_string(),
                    state: "stuck".to_string(),
                    unread_input: Some(Box::new(unread)),
                    ..PaneStateChanged::default()
                },
                PaneStateChanged {
                    pane_id: "p2".to_string(),
                    state: "idle".to_string(),
                    ..PaneStateChanged::default()
                },
            ],
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        assert_eq!(json["panes"][0]["state"], "stuck", "{json}");
        assert_eq!(json["panes"][0]["unread_input"]["bytes"], 2817, "{json}");
        assert_eq!(json["panes"][0]["unread_input"]["program"], "codex", "{json}");
        assert!(json["panes"][1]["unread_input"].is_null(), "{json}");
        let text = window_text(&window, 0, Others::All, false, &Local::default());
        let row = |pane: &str| text.lines().find(|line| line.contains(pane)).unwrap_or_default();
        assert!(row("p1").contains("stuck"), "{text}");
        assert!(row("p1").contains("(codex has not read 2817 bytes of input)"), "{text}");
        assert!(!row("p2").contains("has not read"), "{text}");
    }

    /// A pane's agent session and how it resumes are in `--json`, so a script can restart or
    /// hand over a session without reading the harness's own files; null where there is none.
    #[test]
    fn window_json_gives_an_agents_session_and_its_resume() {
        use zeno_proto::{
            PaneStateChanged, RosterChanged, RosterPane, RosterTab, SessionResume, Window,
        };
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    panes: ["p1", "p2"]
                        .map(|pane| RosterPane {
                            pane_id: pane.to_string(),
                            kind: TERMINAL_KIND,
                            ..RosterPane::default()
                        })
                        .to_vec(),
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            panes: vec![
                PaneStateChanged {
                    pane_id: "p1".to_string(),
                    state: "idle".to_string(),
                    session_id: "s-1".to_string(),
                    resume: Some(Box::new(SessionResume {
                        command: ["claude", "--model", "opus", "--resume", "s-1"]
                            .map(str::to_string)
                            .to_vec(),
                        uncarried: String::new(),
                    })),
                    ..PaneStateChanged::default()
                },
                PaneStateChanged {
                    pane_id: "p2".to_string(),
                    state: "idle".to_string(),
                    ..PaneStateChanged::default()
                },
            ],
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        assert_eq!(json["panes"][0]["session"], "s-1", "{json}");
        assert_eq!(
            json["panes"][0]["resume"],
            serde_json::json!({
                "command": ["claude", "--model", "opus", "--resume", "s-1"],
                "uncarried": null,
            }),
            "{json}"
        );
        assert!(json["panes"][1]["session"].is_null(), "{json}");
        assert!(json["panes"][1]["resume"].is_null(), "{json}");
    }

    /// What applies to a pane reads as two lines saying what decided each, and as the two keys a
    /// pane carries in `zeno window --json`, which a pane on a daemon that says none lacks.
    #[test]
    fn a_panes_thresholds_say_what_set_them_and_why_a_nudge_is_never_sent() {
        use super::pane_thresholds;
        use serde_json::json;
        use zeno_proto::{
            PaneStateChanged, PaneThreshold, PaneThresholds, RosterChanged, RosterPane, RosterTab,
            Window,
        };
        let threshold = |percent: Option<u32>, source: &str, from: &str| {
            Some(PaneThreshold {
                percent,
                source: source.to_string(),
                from: from.to_string(),
                tokens: None,
            })
        };
        let thresholds = PaneThresholds {
            compact_at: threshold(Some(85), "root", ""),
            compact_nudge_at: threshold(Some(90), "directory", "~/src/zeno"),
            nudge_withheld: "at_or_above_compact_at".to_string(),
            compact_at_tokens: None,
            compact_nudge_at_tokens: None,
        };
        assert_eq!(
            pane_thresholds(&thresholds, false),
            "compact at 85%, from the config file's [plugins.compaction]\n\
             nudge at 90%, from the config file's [[directory]] ~/src/zeno; never sent, \
             because this pane is compacted at 85%, which is not above it"
        );
        let off = PaneThresholds {
            compact_at: threshold(None, "harness", "codex"),
            compact_nudge_at: threshold(None, "unset", ""),
            nudge_withheld: String::new(),
            compact_at_tokens: None,
            compact_nudge_at_tokens: None,
        };
        assert_eq!(
            pane_thresholds(&off, false),
            "compact: off, from the config file's [harness.codex]\nnudge: off, nothing sets it"
        );
        assert!(pane_thresholds(&PaneThresholds::default(), false).contains("before Zeno 0.25"));

        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    panes: ["p1", "p2"]
                        .map(|pane| RosterPane {
                            pane_id: pane.to_string(),
                            kind: TERMINAL_KIND,
                            ..RosterPane::default()
                        })
                        .to_vec(),
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            panes: vec![
                PaneStateChanged {
                    pane_id: "p1".to_string(),
                    state: "idle".to_string(),
                    thresholds: Some(Box::new(thresholds)),
                    ..PaneStateChanged::default()
                },
                PaneStateChanged {
                    pane_id: "p2".to_string(),
                    state: "idle".to_string(),
                    ..PaneStateChanged::default()
                },
            ],
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        let p1 = &json["panes"][0];
        assert_eq!(p1["compact_at"], json!({ "percent": 85, "source": "root", "from": null }));
        assert_eq!(
            p1["nudge_at"],
            json!({
                "percent": 90,
                "source": "directory",
                "from": "~/src/zeno",
                "withheld": "at_or_above_compact_at",
            })
        );
        let p2 = json["panes"][1].as_object().unwrap();
        assert!(!p2.contains_key("compact_at") && !p2.contains_key("nudge_at"), "{json}");
    }

    /// A threshold in tokens that anything sets gets a line of its own after the two percents,
    /// and its JSON carries the count.
    #[test]
    fn a_panes_thresholds_in_tokens_print_a_line_each_and_carry_their_count() {
        use super::{pane_thresholds, thresholds_json};
        use serde_json::json;
        use zeno_proto::{PaneThreshold, PaneThresholds};
        let threshold = |percent: Option<u32>, tokens: Option<u64>, source: &str, from: &str| {
            Some(PaneThreshold {
                percent,
                tokens,
                source: source.to_string(),
                from: from.to_string(),
            })
        };
        let in_tokens = PaneThresholds {
            compact_at: threshold(Some(85), None, "root", ""),
            compact_nudge_at: threshold(Some(90), None, "directory", "~/src/zeno"),
            compact_at_tokens: threshold(None, Some(400_000), "pane", ""),
            compact_nudge_at_tokens: threshold(None, None, "root", ""),
            nudge_withheld: String::new(),
        };
        assert_eq!(
            pane_thresholds(&in_tokens, false),
            "compact at 85%, from the config file's [plugins.compaction]\n\
             nudge at 90%, from the config file's [[directory]] ~/src/zeno\n\
             compact at 400000 tokens, set for this pane\n\
             nudge in tokens: off, from the config file's [plugins.compaction]"
        );
        assert_eq!(
            thresholds_json(&in_tokens)["compact_at_tokens"],
            json!({ "tokens": 400_000, "source": "pane", "from": null })
        );
    }

    /// A nudge withheld by its count of tokens says so on its own line and in its own JSON, citing
    /// the count it compacts at, and leaves the unset percent nudge alone.
    #[test]
    fn a_nudge_withheld_in_tokens_says_so_on_its_own_threshold() {
        use super::{pane_thresholds, thresholds_json};
        use serde_json::json;
        use zeno_proto::{PaneThreshold, PaneThresholds};
        let threshold = |percent: Option<u32>, tokens: Option<u64>, source: &str| {
            Some(PaneThreshold { percent, tokens, source: source.to_string(), from: String::new() })
        };
        let withheld = PaneThresholds {
            compact_at: threshold(Some(85), None, "root"),
            compact_nudge_at: threshold(None, None, "unset"),
            compact_at_tokens: threshold(None, Some(400_000), "root"),
            compact_nudge_at_tokens: threshold(None, Some(500_000), "pane"),
            nudge_withheld: "at_or_above_compact_at".to_string(),
        };
        assert_eq!(
            pane_thresholds(&withheld, false),
            "compact at 85%, from the config file's [plugins.compaction]\n\
             nudge: off, nothing sets it\n\
             compact at 400000 tokens, from the config file's [plugins.compaction]\n\
             nudge at 500000 tokens, set for this pane; never sent, because this pane is \
             compacted at 400000 tokens, which is not above it"
        );
        let json = thresholds_json(&withheld);
        assert_eq!(json["nudge_at"], json!({ "percent": null, "source": "unset", "from": null }));
        assert_eq!(json["nudge_at_tokens"]["withheld"], "at_or_above_compact_at", "{json}");
    }

    /// A compaction queued for an agent says on its row what it waits for, naming the sub-agents
    /// that can hold a turn open, and `--json` says which line is queued.
    #[test]
    fn a_queued_compaction_says_what_it_waits_for() {
        use serde_json::json;
        use zeno_proto::{
            AgentFacts, PaneEpisodes, PanePending, PaneStateChanged, RosterChanged, RosterPane,
            RosterTab, Window,
        };
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    panes: ["p1", "p2", "p3"]
                        .map(|pane| RosterPane {
                            pane_id: pane.to_string(),
                            kind: TERMINAL_KIND,
                            ..RosterPane::default()
                        })
                        .to_vec(),
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            panes: vec![
                PaneStateChanged {
                    pane_id: "p1".to_string(),
                    state: "working".to_string(),
                    facts: Some(Box::new(AgentFacts { subagents: 1, ..AgentFacts::default() })),
                    compaction: "queued".to_string(),
                    episodes: Some(Box::new(PaneEpisodes {
                        pending: vec![PanePending::Compaction.into()],
                        ..PaneEpisodes::default()
                    })),
                    ..PaneStateChanged::default()
                },
                PaneStateChanged {
                    pane_id: "p2".to_string(),
                    state: "idle".to_string(),
                    compaction: "follow_up".to_string(),
                    episodes: Some(Box::new(PaneEpisodes {
                        pending: vec![PanePending::FollowUp.into()],
                        ..PaneEpisodes::default()
                    })),
                    ..PaneStateChanged::default()
                },
                PaneStateChanged {
                    pane_id: "p3".to_string(),
                    state: "working".to_string(),
                    ..PaneStateChanged::default()
                },
            ],
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        assert_eq!(json["panes"][0]["pending"], json!(["compaction"]), "{json}");
        assert_eq!(json["panes"][1]["pending"], json!(["follow_up"]), "{json}");
        assert_eq!(json["panes"][2]["pending"], json!([]), "{json}");
        let text = window_text(&window, 0, Others::All, false, &Local::default());
        let row = |pane: &str| text.lines().find(|line| line.contains(pane)).unwrap_or_default();
        assert!(
            row("p1")
                .contains("(compaction queued, waiting for its 1 sub-agent and its turn to end)"),
            "{text}"
        );
        assert!(row("p2").contains("(follow-up queued, waiting for an empty prompt)"), "{text}");
        assert!(!row("p3").contains("queued"), "{text}");
    }

    /// A pane asked to close after its agent's turn says so on its row and in `--json`.
    #[test]
    fn a_queued_close_is_said_beside_the_agent() {
        use serde_json::json;
        use zeno_proto::{
            PaneEpisodes, PaneStateChanged, RosterChanged, RosterPane, RosterTab, Window,
        };
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    panes: ["p1", "p2"]
                        .map(|pane| RosterPane {
                            pane_id: pane.to_string(),
                            kind: TERMINAL_KIND,
                            ..RosterPane::default()
                        })
                        .to_vec(),
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            panes: [("p1", true), ("p2", false)]
                .map(|(pane, closes_after_turn)| PaneStateChanged {
                    pane_id: pane.to_string(),
                    state: "working".to_string(),
                    episodes: Some(Box::new(PaneEpisodes {
                        closes_after_turn,
                        ..PaneEpisodes::default()
                    })),
                    ..PaneStateChanged::default()
                })
                .to_vec(),
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        assert_eq!(json["panes"][0]["closes_after_turn"], json!(true), "{json}");
        assert_eq!(json["panes"][1]["closes_after_turn"], json!(false), "{json}");
        let text = window_text(&window, 0, Others::All, false, &Local::default());
        let row = |pane: &str| text.lines().find(|line| line.contains(pane)).unwrap_or_default();
        assert!(row("p1").contains("(closes after this turn)"), "{text}");
        assert!(!row("p2").contains("closes"), "{text}");
    }

    /// A crashed pane's row says how its agent ended, with the signal's name when one killed it.
    #[test]
    fn a_crashed_pane_says_how_its_agent_ended() {
        use zeno_proto::{
            PaneCrash, PaneEpisodes, PaneStateChanged, RosterChanged, RosterPane, RosterTab, Window,
        };
        let crashed = |pane: &str, exit_status, signal: &str| PaneStateChanged {
            pane_id: pane.to_string(),
            state: "crashed".to_string(),
            episodes: Some(Box::new(PaneEpisodes {
                crash: Some(PaneCrash {
                    number: 1,
                    exit_status,
                    signal: signal.to_string(),
                    ..PaneCrash::default()
                }),
                ..PaneEpisodes::default()
            })),
            ..PaneStateChanged::default()
        };
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    panes: ["p1", "p2"]
                        .map(|pane| RosterPane {
                            pane_id: pane.to_string(),
                            kind: TERMINAL_KIND,
                            ..RosterPane::default()
                        })
                        .to_vec(),
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            panes: vec![crashed("p1", 139, "SIGSEGV"), crashed("p2", 3, "")],
            ..Window::default()
        };
        let text = unstyled(&window_text(&window, 0, Others::All, false, &Local::default()));
        let row = |pane: &str| text.lines().find(|line| line.contains(pane)).unwrap_or_default();
        assert!(
            row("p1").contains("crashed") && row("p1").contains("· exit 139 (SIGSEGV)"),
            "{text}"
        );
        assert!(row("p2").ends_with("· exit 3"), "{text}");
    }

    #[test]
    fn a_pane_left_out_of_the_sidebar_says_so_on_its_row() {
        use zeno_proto::{RosterChanged, RosterPane, RosterTab, Window};
        let pane = |name: &str, show_in_sidebar| RosterPane {
            pane_id: name.to_string(),
            callsign: name.to_string(),
            on_screen: true,
            show_in_sidebar,
            ..RosterPane::default()
        };
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    on_screen: true,
                    panes: vec![
                        pane("otter", None),
                        pane("cobalt", Some(true)),
                        pane("maple", Some(false)),
                    ],
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            ..Window::default()
        };

        let text = unstyled(&window_text(&window, 0, Others::All, false, &Local::default()));

        let marked: Vec<&str> =
            text.lines().filter(|line| line.contains("(not in the sidebar)")).collect();
        assert_eq!(marked.len(), 1, "{text}");
        assert!(marked[0].contains("maple"), "{text}");
    }

    /// A hidden pane's row in `--json` says what its agent is doing in the same fields a row in
    /// the window does, so one filter reads both.
    #[test]
    fn a_hidden_pane_carries_what_its_agent_is_doing() {
        use zeno_proto::{
            AgentFacts, PaneStateChanged, RosterChanged, RosterPane, RosterTab, UnreadInput, Window,
        };
        let window = Window {
            roster: Some(RosterChanged {
                hidden: vec![RosterTab {
                    tab_id: "t9".to_string(),
                    panes: vec![RosterPane { pane_id: "p9".to_string(), ..RosterPane::default() }],
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            panes: vec![PaneStateChanged {
                pane_id: "p9".to_string(),
                state: "stuck".to_string(),
                state_since_ms: 1_700_000_000_000,
                idle_since_ms: None,
                last_input_at_ms: Some(1_700_000_000_500),
                facts: Some(Box::new(AgentFacts {
                    context_used: Some(0.4),
                    context_tokens: Some(80_000),
                    ..AgentFacts::default()
                })),
                unread_input: Some(Box::new(UnreadInput {
                    bytes: 12,
                    program: "codex".to_string(),
                    since_ms: 1_700_000_000_250,
                    ..UnreadInput::default()
                })),
                ..PaneStateChanged::default()
            }],
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        let hidden = &json["hidden"][0]["panes"][0];
        assert_eq!(hidden["state"], "stuck", "{json}");
        assert_eq!(hidden["state_since_ms"], 1_700_000_000_000_i64, "{json}");
        assert!(hidden["rest"].is_null(), "{json}");
        assert_eq!(hidden["last_input_at_ms"], 1_700_000_000_500_u64, "{json}");
        assert_eq!(hidden["unread_input"]["program"], "codex", "{json}");
        assert_eq!(hidden["unread_input"]["since_ms"], 1_700_000_000_250_i64, "{json}");
        assert!(hidden["unread_input"].get("since").is_none(), "{json}");
        assert!(hidden["facts"]["context_used"].as_f64().is_some_and(|used| used > 0.39), "{json}");
        assert_eq!(hidden["facts"]["context_tokens"], 80_000_u64, "{json}");
    }

    /// Every pane in `--json` says whose helper it is, wherever it is held, and null for a pane
    /// nobody made as one.
    #[test]
    fn every_pane_says_whose_helper_it_is() {
        use zeno_proto::{RosterChanged, RosterPane, RosterTab, Window};
        let pane = |id: &str, parent: &str| RosterPane {
            kind: TERMINAL_KIND,
            pane_id: id.to_string(),
            parent: parent.to_string(),
            ..RosterPane::default()
        };
        let tab =
            |id: &str, panes| RosterTab { tab_id: id.to_string(), panes, ..RosterTab::default() };
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![tab("t1", vec![pane("p1", ""), pane("p2", "p1")])],
                hidden: vec![tab("t2", vec![pane("p3", "p1")])],
                ..RosterChanged::default()
            }),
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        assert!(json["panes"][0]["parent"].is_null(), "{json}");
        assert_eq!(json["panes"][1]["parent"], "p1", "{json}");
        assert_eq!(json["hidden"][0]["panes"][0]["parent"], "p1", "{json}");
    }

    /// A window with a parent on screen, its hidden helpers and a helper of one of them, a helper
    /// split beside it, and a hidden helper of a pane no window lists.
    fn helpers_window() -> zeno_proto::Window {
        use zeno_proto::{PaneStateChanged, RosterChanged, RosterPane, RosterTab, Window};
        let pane = |id: &str, word: &str, parent: &str, quiet: bool| RosterPane {
            kind: TERMINAL_KIND,
            pane_id: id.to_string(),
            callsign: word.to_string(),
            name: word.to_string(),
            label: format!("🤖 {word}"),
            beside_callsign: format!("🤖 {word}"),
            parent: parent.to_string(),
            quiet,
            ..RosterPane::default()
        };
        let tab =
            |id: &str, panes| RosterTab { tab_id: id.to_string(), panes, ..RosterTab::default() };
        Window {
            roster: Some(RosterChanged {
                tabs: vec![tab(
                    "t1",
                    vec![pane("p1", "lead", "", false), pane("p2", "beside", "p1", false)],
                )],
                hidden: vec![
                    tab(
                        "t2",
                        vec![
                            pane("p3", "otter", "p1", false),
                            pane("p4", "maple", "p1", true),
                            pane("p5", "cobalt", "p3", false),
                        ],
                    ),
                    tab("t3", vec![pane("p6", "stray", "p9gone", false)]),
                ],
                ..RosterChanged::default()
            }),
            panes: ["p1", "p2", "p3", "p4", "p5", "p6"]
                .map(|pane| PaneStateChanged {
                    pane_id: pane.to_string(),
                    state: "idle".to_string(),
                    ..PaneStateChanged::default()
                })
                .to_vec(),
            ..Window::default()
        }
    }

    fn unstyled(text: &str) -> String {
        anstream::adapter::strip_str(text).to_string()
    }

    /// A parent's hidden helpers are listed under its row, by their callsigns as every pane is, a
    /// level in for each generation, and their tab leaves the hidden list once it has nothing
    /// else in it.
    #[test]
    fn hidden_helpers_are_listed_under_their_parent() {
        let text =
            unstyled(&window_text(&helpers_window(), 0, Others::All, false, &Local::default()));
        let rows: Vec<&str> = text.lines().map(str::trim_end).collect();
        let lead = rows.iter().position(|row| row.contains("lead ")).expect("the parent is listed");
        let expected = [
            "lead        idle    🤖 lead  3 helpers",
            "  otter     idle    🤖 otter  1 helper  (hidden)",
            "    cobalt  idle    🤖 cobalt  (hidden)",
            "  maple     idle    🤖 maple  (hidden, quiet)",
            "beside      idle    🤖 beside  (helper of lead)",
        ];
        let listed: Vec<&str> = rows[lead..lead + 5].iter().map(|row| row.trim_start()).collect();
        let expected: Vec<&str> = expected.iter().map(|row| row.trim_start()).collect();
        assert_eq!(listed, expected, "\n{text}");
        // Each generation a level further in than its parent's name.
        let name_at = |row: usize, name: &str| rows[row].find(name);
        let parent_at = name_at(lead, "lead");
        let levels = [(1, "otter", 2), (2, "cobalt", 4), (3, "maple", 2)];
        for (row, name, indent) in levels {
            assert_eq!(name_at(lead + row, name), parent_at.map(|at| at + indent), "\n{text}");
        }
        assert!(!text.contains("t2"), "the helpers' tab has nothing left to list:\n{text}");
        // A helper whose parent nothing lists stays hidden, and says whose it is.
        let stray = rows.iter().position(|row| row.contains("stray")).expect("the stray is listed");
        assert!(rows[..stray].contains(&"hidden"), "{text}");
        assert!(rows[stray].ends_with("(helper of p9gone)"), "{text}");
    }

    #[test]
    fn shown_helpers_stay_under_their_parent_in_the_window_listing() {
        use zeno_proto::{ViewPane, ViewTree, ViewTreePane, ViewTreeSplit, view_tree};

        let mut window = helpers_window();
        let roster = window.roster.as_mut().unwrap();
        let mut shown = roster.hidden.remove(0);
        let grandchild = shown.panes.pop().unwrap();
        roster.hidden.push(zeno_proto::RosterTab {
            tab_id: "t4".to_string(),
            panes: vec![grandchild],
            ..zeno_proto::RosterTab::default()
        });
        for pane in &mut shown.panes {
            pane.under.clone_from(&pane.parent);
            pane.on_screen = true;
        }
        shown.on_screen = true;
        shown.nested_helpers = true;
        roster.tabs.push(shown);
        window.view.get_or_insert_default().keyboard_pane_id = "p4".to_string();

        let text = unstyled(&window_text(&window, 0, Others::All, true, &Local::default()));
        let rows: Vec<_> = text.lines().collect();
        let lead = rows.iter().position(|row| row.contains("lead")).unwrap();
        let otter_at = rows[lead + 1].find("otter").unwrap();
        assert_eq!(otter_at, rows[lead].find("lead").unwrap() + 2, "{text}");
        assert!(!rows[lead + 1].contains("hidden"), "{text}");
        assert!(rows[lead + 2].contains("cobalt") && rows[lead + 2].contains("hidden"), "{text}");
        assert!(rows[lead + 3].contains("▸") && rows[lead + 3].contains("maple"), "{text}");
        assert!(!rows[lead + 3].contains("hidden"), "{text}");
        assert!(!text.contains("t2"), "{text}");

        let pane_leaf = |pane: &str| ViewTree {
            node: Some(view_tree::Node::Pane(ViewTreePane {
                pane: Some(ViewPane { pane_id: pane.to_string(), ..ViewPane::default() }),
                ..ViewTreePane::default()
            })),
        };
        window.layouts.push(zeno_proto::TabLayout {
            tab_id: "t2".to_string(),
            tree: Some(ViewTree {
                node: Some(view_tree::Node::Split(Box::new(ViewTreeSplit {
                    axis: "columns".to_string(),
                    ratio: 0.5,
                    first: Some(Box::new(pane_leaf("p3"))),
                    second: Some(Box::new(pane_leaf("p4"))),
                }))),
            }),
            ..zeno_proto::TabLayout::default()
        });
        let listing = unstyled(&window_text(&window, 0, Others::All, true, &Local::default()));
        assert!(listing.contains("t2"), "{listing}");
        assert_eq!(listing.matches("🤖 otter").count(), 1, "{listing}");
    }

    #[test]
    fn a_colored_helpers_tab_keeps_its_heading_when_shown_or_hidden() {
        for shown in [false, true] {
            let mut window = helpers_window();
            let roster = window.roster.as_mut().unwrap();
            let mut helpers = roster.hidden.remove(0);
            roster.hidden.clear();
            helpers.color = "blue".to_string();
            for pane in &mut helpers.panes {
                pane.under.clone_from(&pane.parent);
            }
            if shown {
                helpers.nested_helpers = true;
                roster.tabs.push(helpers);
            } else {
                roster.hidden.push(helpers);
            }
            let text = unstyled(&window_text(&window, 0, Others::All, true, &Local::default()));
            let rows: Vec<_> = text.lines().collect();
            let caption =
                rows.iter().position(|row| row.contains("t2") && row.contains("color=blue"));
            assert!(caption.is_some(), "{text}");
            if !shown {
                assert_eq!(rows[caption.unwrap() - 1], "hidden", "{text}");
            }
            assert_eq!(text.matches("🤖 otter").count(), 1, "{text}");
        }
    }

    #[test]
    fn the_listing_uses_the_helper_order_shared_with_the_sidebar() {
        use zeno_proto::{RosterChanged, RosterPane, RosterTab, Window};
        let fixture = include_str!("../../../corpus/snapshots/helper-list-order.txt");
        let mut lines = fixture.lines().skip(1);
        let expected: Vec<_> = lines.next().unwrap().split_whitespace().collect();
        let mut roster = RosterChanged {
            tabs: vec![RosterTab {
                tab_id: "work".to_string(),
                place: 1,
                panes: vec![RosterPane {
                    pane_id: "parent".to_string(),
                    callsign: "parent".to_string(),
                    ..RosterPane::default()
                }],
                ..RosterTab::default()
            }],
            ..RosterChanged::default()
        };
        for line in lines {
            let fields: Vec<_> = line.split_whitespace().collect();
            let shown = fields[3] == "shown";
            let tab = RosterTab {
                tab_id: fields[1].to_string(),
                nested_helpers: shown,
                panes: vec![RosterPane {
                    pane_id: fields[2].to_string(),
                    callsign: fields[2].to_string(),
                    parent: "parent".to_string(),
                    under: "parent".to_string(),
                    helper_order: fields[0].parse().unwrap(),
                    ..RosterPane::default()
                }],
                ..RosterTab::default()
            };
            if shown {
                roster.tabs.push(tab);
            } else {
                roster.hidden.push(tab);
            }
        }
        let window = Window { roster: Some(roster), ..Window::default() };
        let text = unstyled(&window_text(&window, 0, Others::All, true, &Local::default()));
        let labels: Vec<_> = text
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|label| expected.contains(label))
            .collect();
        assert_eq!(labels, expected, "{text}");
        assert!(!text.contains("t-a") && !text.contains("t-z"), "{text}");
    }

    /// The columns stay in line through an indented helper: its state starts where its parent's
    /// does.
    #[test]
    fn a_helpers_row_keeps_the_columns_in_line() {
        let text =
            unstyled(&window_text(&helpers_window(), 0, Others::All, false, &Local::default()));
        let column = |pane: &str| {
            let row = text.lines().find(|row| row.contains(pane)).unwrap_or_default();
            row.find("idle")
        };
        assert_eq!(column("lead "), column("cobalt"), "{text}");
        assert_eq!(column("lead "), column("otter"), "{text}");
    }

    /// A pane whose daemon the window cannot reach says what it read before, and nothing that
    /// would pass for the present: no context, no colour of a live state, and `--json` keeps
    /// the old state apart from `state` so a filter on `blocked` does not find it.
    #[test]
    fn an_unreachable_pane_says_what_it_was_and_nothing_more() {
        use zeno_proto::{
            AgentFacts, PaneStateChanged, RosterChanged, RosterPane, RosterTab, Window,
        };
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    panes: ["p1", "p2"]
                        .map(|pane| RosterPane {
                            pane_id: pane.to_string(),
                            kind: TERMINAL_KIND,
                            subtitle: "✳ Compacting".to_string(),
                            ..RosterPane::default()
                        })
                        .to_vec(),
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            panes: vec![
                PaneStateChanged {
                    pane_id: "p1".to_string(),
                    state: "unreachable".to_string(),
                    last_state: "blocked".to_string(),
                    idle_since_ms: Some(1_700_000_000_000),
                    last_input_at_ms: Some(1_700_000_000_100),
                    facts: Some(Box::new(AgentFacts {
                        context_used: Some(41.0),
                        ..AgentFacts::default()
                    })),
                    rang: true,
                    reported: true,
                    ..PaneStateChanged::default()
                },
                PaneStateChanged {
                    pane_id: "p2".to_string(),
                    state: "idle".to_string(),
                    idle_since_ms: Some(1_700_000_000_200),
                    last_input_at_ms: Some(1_700_000_000_300),
                    ..PaneStateChanged::default()
                },
            ],
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        assert_eq!(json["panes"][0]["state"], "unreachable", "{json}");
        assert_eq!(json["panes"][0]["last_state"], "blocked", "{json}");
        assert!(json["panes"][1]["last_state"].is_null(), "{json}");
        for stale in [
            "facts",
            "progress",
            "unread_input",
            "rang",
            "reported",
            "subtitle",
            "rest",
            "last_input_at_ms",
        ] {
            assert!(json["panes"][0].get(stale).is_none(), "{stale} read as current: {json}");
            assert!(json["panes"][1].get(stale).is_some(), "a live pane lost {stale}: {json}");
        }
        let text = window_text(&window, 0, Others::All, false, &Local::default());
        let row = |pane: &str| text.lines().find(|line| line.contains(pane)).unwrap_or_default();
        assert!(row("p1").contains("unreachable"), "{text}");
        assert!(row("p1").contains("(was blocked)"), "{text}");
        assert!(!row("p1").contains("context"), "a dead pane's context read as current: {text}");
        assert!(!row("p1").contains("Compacting"), "a dead pane's title read as current: {text}");
        assert!(row("p2").contains("Compacting"), "a live pane lost its title: {text}");
        assert!(!row("p2").contains("was"), "{text}");
        assert_eq!(
            agent_style("unreachable"),
            QUIET,
            "an unreachable pane took a live state's colour"
        );
    }

    /// Under `--layout`, a pane in another window, open or closed, has a frame in its own tab like
    /// a pane here, and one in a tab the answer did not lay out has none.
    #[test]
    fn every_windows_panes_are_laid_out() {
        use zeno_proto::{
            OtherWindow, PanePlace, RosterChanged, RosterPane, RosterTab, TabLayout, Window,
        };
        let tab = |tab: &str, pane: &str| RosterTab {
            tab_id: tab.to_string(),
            panes: vec![RosterPane { pane_id: pane.to_string(), ..RosterPane::default() }],
            ..RosterTab::default()
        };
        let laid_out = |tab: &str, pane: &str| TabLayout {
            tab_id: tab.to_string(),
            places: vec![PanePlace {
                pane_id: pane.to_string(),
                width: 1.0,
                height: 1.0,
                ..PanePlace::default()
            }],
            ..TabLayout::default()
        };
        let window = Window {
            name: "window-1".to_string(),
            roster: Some(RosterChanged { tabs: vec![tab("t1", "p1")], ..RosterChanged::default() }),
            windows: vec![
                OtherWindow { name: "window-2".to_string(), pid: 7, tabs: vec![tab("t2", "p2")] },
                OtherWindow { name: "window-3".to_string(), pid: 0, tabs: vec![tab("t3", "p3")] },
            ],
            layouts: vec![laid_out("t1", "p1"), laid_out("t3", "p3")],
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        assert_eq!(json["panes"][0]["frame"]["width"], 1.0, "{json}");
        let closed = &json["other_windows"][1]["tabs"][0]["panes"][0];
        assert_eq!(closed["frame"]["height"], 1.0, "a closed window's pane: {json}");
        let unlaid = &json["other_windows"][0]["tabs"][0]["panes"][0];
        assert!(unlaid["frame"].is_null(), "a pane in a tab nothing laid out: {json}");
    }

    /// Closed windows are one line in the plain listing, which says how many of their panes wait
    /// on somebody. `--layout` still draws their tabs, and `window list --closed` says which
    /// window those panes are in.
    #[test]
    fn closed_windows_are_one_line_that_counts_the_panes_needing_somebody() {
        use zeno_proto::{
            OtherWindow, PaneStateChanged, Response, RosterPane, RosterTab, TabLayout, Window,
            response,
        };
        let holding = |tab: &str, panes: &[&str]| RosterTab {
            tab_id: tab.to_string(),
            panes: panes
                .iter()
                .map(|pane| RosterPane { pane_id: pane.to_string(), ..RosterPane::default() })
                .collect(),
            ..RosterTab::default()
        };
        let other = |name: &str, pid: u32, tab: RosterTab| OtherWindow {
            name: name.to_string(),
            pid,
            tabs: vec![tab],
        };
        let state = |pane: &str, state: &str| PaneStateChanged {
            pane_id: pane.to_string(),
            state: state.to_string(),
            ..PaneStateChanged::default()
        };
        let mut window = Window {
            name: "window-1".to_string(),
            windows: vec![
                other("window-2", 7, holding("t2", &["p-open"])),
                other("window-3", 0, holding("t3", &["p-blocked", "p-stuck", "p-idle"])),
                other("window-4", 0, holding("t4", &["p-crashed"])),
            ],
            panes: vec![
                state("p-open", "blocked"),
                state("p-blocked", "blocked"),
                state("p-stuck", "stuck"),
                state("p-idle", "idle"),
                state("p-crashed", "crashed"),
            ],
            ..Window::default()
        };
        let said = |window: &Window| {
            unstyled(&window_text(window, 0, Others::All, false, &Local::default()))
        };

        let text = said(&window);
        assert!(text.contains("p-open"), "an open window's tabs are listed: {text}");
        let line = "2 closed windows, 4 panes, 3 need attention: zeno window list --closed";
        assert!(text.lines().any(|said| said == line), "{text}");
        assert!(!text.contains("p-blocked") && !text.contains("window-3"), "{text}");

        let answer = Response { payload: Some(response::Payload::Window(window.clone())) };
        let listed = unstyled(&windows(&[("s".to_string(), Ok(answer))], None, true, false));
        assert!(listed.contains("3 panes, 1 tab, 2 need attention"), "{listed}");
        assert!(listed.contains("1 pane, 1 tab, 1 needs attention"), "{listed}");

        window.windows.remove(2);
        window.panes.retain(|pane| pane.state == "idle");
        let text = said(&window);
        let line = "1 closed window, 3 panes: zeno window list --closed";
        assert!(text.lines().any(|said| said == line), "{text}");

        window.layouts = vec![TabLayout { tab_id: "t9".to_string(), ..TabLayout::default() }];
        let drawn = said(&window);
        assert!(drawn.contains("window-3 (closed)") && drawn.contains("p-idle"), "{drawn}");
    }

    /// `panes` lists every window's panes, each saying which window
    /// holds it; a pane another window holds has no place, screen or keyboard here.
    #[test]
    fn panes_lists_every_windows_panes_with_the_window_holding_each() {
        use serde_json::{Value, json};
        use zeno_proto::{OtherWindow, RosterChanged, RosterPane, RosterTab, Window};
        let tab = |tab: &str, pane: &str| RosterTab {
            tab_id: tab.to_string(),
            panes: vec![RosterPane { pane_id: pane.to_string(), ..RosterPane::default() }],
            ..RosterTab::default()
        };
        let window = Window {
            name: "window-1".to_string(),
            roster: Some(RosterChanged {
                tabs: vec![tab("t1", "p1")],
                hidden: vec![tab("t9", "p9")],
                ..RosterChanged::default()
            }),
            windows: vec![OtherWindow {
                name: "window-2".to_string(),
                pid: 7,
                tabs: vec![tab("t2", "p2")],
            }],
            ..Window::default()
        };
        let json = window_json(&window, Others::All, &Local::default());
        let rows: Vec<(&str, &Value, &str, &Value)> = json["panes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let text = |key: &str| row[key].as_str().unwrap_or_default();
                (text("pane"), &row["window"], text("layout"), &row["on_screen"])
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("p1", &json!("window-1"), "tiled", &json!(false)),
                ("p2", &json!("window-2"), "tiled", &json!(false)),
                ("p9", &Value::Null, "hidden", &json!(false)),
            ],
            "{json}"
        );
        let elsewhere = &json["panes"][1];
        assert_eq!(elsewhere["tab"], "t2", "{json}");
        assert_eq!(elsewhere["keyboard"], false, "{json}");
        assert!(elsewhere["rect"].is_null(), "{json}");

        let daemons = window_json(&window, Others::None, &Local::default());
        let panes: Vec<&Value> = daemons["panes"].as_array().unwrap().iter().collect();
        assert_eq!(panes.len(), 2, "a daemon's answer has no other windows: {daemons}");
        assert!(panes.iter().all(|row| row["window"].is_null()), "{daemons}");
    }

    /// A zoomed tab is drawn as the pane filling it, at the size its daemon gives it, and the
    /// panes behind the zoom are named rather than drawn at sizes from before it.
    #[test]
    fn a_zoomed_tab_is_drawn_as_the_pane_that_fills_it() {
        use zeno_proto::{
            PaneGrid, RosterChanged, RosterPane, RosterTab, TabLayout, ViewPane, ViewTree,
            ViewTreePane, ViewTreeSplit, Window, view_tree,
        };
        let leaf = |pane: &str, daemon: &str| ViewTree {
            node: Some(view_tree::Node::Pane(ViewTreePane {
                daemon_id: daemon.to_string(),
                pane: Some(ViewPane { pane_id: pane.to_string(), ..ViewPane::default() }),
            })),
        };
        let columns = |first: ViewTree, second: ViewTree| ViewTree {
            node: Some(view_tree::Node::Split(Box::new(ViewTreeSplit {
                axis: "columns".to_string(),
                ratio: 0.5,
                first: Some(Box::new(first)),
                second: Some(Box::new(second)),
            }))),
        };
        let grid = |pane: &str, cols: u32| PaneGrid {
            pane_id: pane.to_string(),
            cols,
            rows: 40,
            ..PaneGrid::default()
        };
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    panes: ["p1", "p2"]
                        .map(|pane| RosterPane {
                            pane_id: pane.to_string(),
                            kind: TERMINAL_KIND,
                            ..RosterPane::default()
                        })
                        .to_vec(),
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            layouts: vec![TabLayout {
                tab_id: "t1".to_string(),
                tree: Some(columns(leaf("p1", "local"), leaf("p2", "local"))),
                zoomed_pane_id: "p1".to_string(),
                ..TabLayout::default()
            }],
            grids: vec![grid("p1", 160), grid("p2", 79)],
            ..Window::default()
        };
        let text = window_text(&window, 0, Others::All, false, &Local::default());
        assert!(text.contains("160x40"), "the zoomed pane is drawn at its size: {text}");
        assert!(!text.contains("79x40"), "a pane behind the zoom is drawn: {text}");
        assert!(text.contains("behind the zoom: p2"), "{text}");
    }

    /// A zoom fills the whole tab, so the panes on another machine are behind it too rather than
    /// drawn beside it.
    #[test]
    fn a_zoom_with_the_keyboard_is_drawn_filling_a_tab_on_two_machines() {
        use zeno_proto::{
            PaneGrid, RosterChanged, RosterPane, RosterTab, TabLayout, ViewPane, ViewTree,
            ViewTreePane, ViewTreeSplit, Window, view_tree,
        };
        let leaf = |pane: &str, daemon: &str| ViewTree {
            node: Some(view_tree::Node::Pane(ViewTreePane {
                daemon_id: daemon.to_string(),
                pane: Some(ViewPane { pane_id: pane.to_string(), ..ViewPane::default() }),
            })),
        };
        let columns = |first: ViewTree, second: ViewTree| ViewTree {
            node: Some(view_tree::Node::Split(Box::new(ViewTreeSplit {
                axis: "columns".to_string(),
                ratio: 0.5,
                first: Some(Box::new(first)),
                second: Some(Box::new(second)),
            }))),
        };
        let grid = |pane: &str, cols: u32| PaneGrid {
            pane_id: pane.to_string(),
            cols,
            rows: 40,
            ..PaneGrid::default()
        };
        let window = Window {
            roster: Some(RosterChanged {
                tabs: vec![RosterTab {
                    tab_id: "t1".to_string(),
                    panes: ["p1", "p2", "p3"]
                        .map(|pane| RosterPane {
                            pane_id: pane.to_string(),
                            kind: TERMINAL_KIND,
                            ..RosterPane::default()
                        })
                        .to_vec(),
                    ..RosterTab::default()
                }],
                ..RosterChanged::default()
            }),
            layouts: vec![TabLayout {
                tab_id: "t1".to_string(),
                tree: Some(columns(
                    leaf("p1", "laptop"),
                    columns(leaf("p2", "devenv"), leaf("p3", "devenv")),
                )),
                zoomed_pane_id: "p3".to_string(),
                ..TabLayout::default()
            }],
            grids: vec![grid("p1", 79), grid("p2", 39), grid("p3", 160)],
            ..Window::default()
        };
        let text = window_text(&window, 0, Others::All, false, &Local::default());
        assert!(text.contains("zoomed on p3"), "{text}");
        assert!(text.contains("160x40"), "the zoomed pane is drawn at its size: {text}");
        assert!(
            !text.contains("79x40"),
            "the other machine's pane is drawn beside the zoom: {text}"
        );
        assert!(text.contains("behind the zoom: p1, p2"), "{text}");
    }

    /// Idle and unknown are the resting answer and the row already prints the word, so neither
    /// earns a hue. The invented state is this file's half of the window's rule that a state we
    /// could not read is unknown and never idle: bare says nothing, where a hue would say
    /// something wrong.
    #[test]
    fn resting_states_carry_no_hue() {
        assert_eq!(agent_style("idle"), QUIET);
        assert_eq!(agent_style("unknown"), QUIET);
        assert_eq!(agent_style("compacting"), QUIET);
    }

    /// One unit per row, the largest that fits, so a glance down the column compares orders of
    /// magnitude. The boundaries are where a row changes unit.
    #[test]
    fn a_duration_reads_in_its_largest_whole_unit() {
        let now = 1_757_700_000_000;
        assert_eq!(held_for(now - 59_999, now), "59s");
        assert_eq!(held_for(now - 60_000, now), "1m");
        assert_eq!(held_for(now - 3_599_999, now), "59m");
        assert_eq!(held_for(now - 3_600_000, now), "1h");
        assert_eq!(held_for(now - 86_400_000, now), "1d");
    }

    /// Zero is a window older than the field, which has nothing to say; a stamp from the future
    /// is two clocks disagreeing, and a negative duration would be a wrong thing to print.
    #[test]
    fn a_duration_nobody_stamped_or_from_the_future_says_nothing_wrong() {
        let now = 1_757_700_000_000;
        assert_eq!(held_for(0, now), "");
        assert_eq!(held_for(now + 5_000, now), "0s");
    }

    /// When OSC 7501 overrides an agent pane's displayed state, the row notes the detector state
    /// that `pane wait --until` still follows. A plain pane has no detector state and prints no
    /// such note.
    #[test]
    fn an_agent_pane_with_diverging_osc_7501_display_state_notes_its_detector_state() {
        use zeno_proto::{
            PaneProgramStatus, PaneStateChanged, PaneStateSource, ProgramStatus, program_status,
        };

        let osc_error = Some(Box::new(PaneProgramStatus {
            display_id: Some(String::new()),
            records: vec![ProgramStatus {
                id: String::new(),
                state: program_status::State::Error.into(),
                ..ProgramStatus::default()
            }],
        }));

        let agent = PaneStateChanged {
            state: "idle".to_string(),
            state_source: PaneStateSource::Process.into(),
            program_status: osc_error.clone(),
            ..PaneStateChanged::default()
        };
        assert_eq!(super::display_state(&agent), "error");
        assert!(agent_notes(&agent).contains(&"(detector: idle)".to_string()));

        for plain_source in [PaneStateSource::Unspecified, PaneStateSource::Process] {
            let plain = PaneStateChanged {
                state: "unknown".to_string(),
                state_source: plain_source.into(),
                program_status: osc_error.clone(),
                ..PaneStateChanged::default()
            };
            assert_eq!(super::display_state(&plain), "error");
            assert!(
                !agent_notes(&plain).iter().any(|note| note.contains("detector")),
                "plain pane ({plain_source:?}) should not note a detector state: {:?}",
                agent_notes(&plain)
            );
        }
    }

    #[test]
    fn a_question_of_the_panes_type_says_why_the_pane_is_blocked() {
        let asking = zeno_proto::PaneStateChanged {
            pane_id: "p1".to_string(),
            state: "blocked".to_string(),
            compaction: "queued".to_string(),
            asks: Some(Box::new(zeno_proto::PaneAsks {
                r#type: "files.browser".to_string(),
                title: "Delete notes.md?".to_string(),
                agent_state: "working".to_string(),
            })),
            ..Default::default()
        };
        let rows = zeno_proto::RosterPane {
            kind: Some(zeno_proto::roster_pane::Kind::Rows(zeno_proto::Rows {})),
            ..Default::default()
        };
        assert_eq!(pane_state(Some(&rows), Some(&asking)), "blocked");
        let notes = agent_notes(&asking);
        assert_eq!(notes[0], "(files.browser asks: Delete notes.md?)");
        assert!(notes[1].contains("its turn to end"), "the agent's own state decides: {notes:?}");
        assert!(super::pane_state_answer(&asking, false).contains(&notes[0]));
        let json: serde_json::Value =
            serde_json::from_str(&super::pane_state_answer(&asking, true)).unwrap();
        assert_eq!(json["asks"]["agent_state"], "working");

        let rows = zeno_proto::RosterPane {
            pane_id: "p1".to_string(),
            subtitle: "files.browser asks: Delete notes.md?".to_string(),
            ..rows
        };
        let tab = zeno_proto::RosterTab { panes: vec![rows], ..Default::default() };
        let roster = zeno_proto::RosterChanged { tabs: vec![tab], ..Default::default() };
        let window =
            zeno_proto::Window { roster: Some(roster), panes: vec![asking], ..Default::default() };
        let text = unstyled(&window_text(&window, 0, Others::All, false, &Local::default()));
        assert_eq!(text.matches("Delete notes.md?").count(), 1, "{text}");
    }

    #[test]
    fn a_decoration_says_its_color_and_null_when_it_has_none() {
        let mut decoration = zeno_proto::PaneDecoration {
            text: "opus·XH".into(),
            color: "#d97757".into(),
            ..Default::default()
        };
        assert_eq!(super::decoration_json(&decoration)["color"], "#d97757");
        decoration.color.clear();
        assert!(super::decoration_json(&decoration)["color"].is_null());
    }
}
