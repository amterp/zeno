//! `zeno pane detect` and `zeno pane capture`: what agent detection makes of a pane's
//! screen, rule by rule, and the screen saved to a file to judge again later.
//!
//! The daemon sends facts - the screen as detection reads it, its foreground, what it publishes
//! and the manifest it judged by - and the explaining happens here, with zeno-detect's own
//! evaluator. So a live pane, a manifest not yet saved and a screen saved months ago are all read
//! by the code a pane's detection runs, and a saved screen needs no daemon at all.

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};

use prost::Message;
use serde_json::{Value, json};
use zeno_daemon_proto as daemon_proto;
use zeno_detect::{
    Agent, CAPTURE_FORMAT, Capture, Draft, Explanation, Foreground, Identified, Manifest,
    Manifests, Pass, Prompt, RecordedProcess, Sources, Written,
};

use crate::Trouble;

/// What `pane detect` reads a screen with: a manifest file named on the command line, or else
/// whatever is in use.
pub(crate) struct Judging<'a> {
    pub(crate) manifest: Option<&'a DraftFile>,
    /// Where a person's overrides live, for a saved screen judged with what is in use.
    pub(crate) overrides: Option<PathBuf>,
    /// The harness directories, likewise.
    pub(crate) directories: crate::harness::HarnessDirectories,
}

impl Judging<'_> {
    fn sources(&self) -> Sources<'_> {
        Sources {
            shipped: self.directories.shipped.as_deref(),
            packages: &self.directories.packages,
            synced: self.directories.synced.as_deref(),
            harnesses: self.directories.harnesses.as_deref(),
            overrides: self.overrides.as_deref(),
            ..Sources::default()
        }
    }
}

/// A manifest file somebody is writing, named by `--manifest`, read once and as the override it
/// would become, or as the harness directory's it is, so a file the daemon would ignore is refused
/// with the daemon's reason.
pub(crate) struct DraftFile {
    path: PathBuf,
    /// The name it would have as an override file, which the loader orders overrides by.
    override_path: PathBuf,
    written: Written,
    text: String,
}

impl DraftFile {
    pub(crate) fn read(path: &Path) -> Result<DraftFile, Trouble> {
        let refused = |problem: String| refused_draft(path, &problem);
        let as_override = zeno_detect::read_override(path);
        if as_override.is_err()
            && path.file_name().is_some_and(|name| name == zeno_detect::MANIFEST_FILE)
            && let Some(directory) = path.parent()
        {
            // The loader goes by the name a directory is reached by, a symlink's included, so only
            // a path that does not end in a name is resolved.
            let directory = match directory.file_name() {
                Some(_) => directory.to_path_buf(),
                None => directory.canonicalize().map_err(|error| refused(error.to_string()))?,
            };
            let (written, text) =
                zeno_detect::read_harness_manifest(&directory).map_err(refused)?;
            let override_path = path.with_file_name(format!("{}.toml", written.id()));
            return Ok(DraftFile { path: path.to_path_buf(), override_path, written, text });
        }
        let (written, text) = as_override.map_err(refused)?;
        let path = path.to_path_buf();
        Ok(DraftFile { override_path: path.clone(), path, written, text })
    }

    /// The harness it extends, whose manifest in use on the pane's machine a live pane's capture
    /// is asked to carry.
    pub(crate) fn base(&self) -> Option<&str> {
        self.written.extends()
    }
}

fn refused_draft(path: &Path, problem: &str) -> Trouble {
    Trouble::Refused(format!("{} is not a manifest Zeno can use: {problem}", path.display()))
}

/// Asks a capture to carry the manifest that `draft` extends, as the pane's machine has it.
pub(crate) fn ask_for_base(request: &mut zeno_proto::Request, draft: &DraftFile) {
    if let (Some(zeno_proto::request::Payload::CapturePane(capture)), Some(base)) =
        (&mut request.payload, draft.base())
    {
        capture.base = base.to_string();
    }
}

/// Where a manifest being written finds the manifest it extends.
#[derive(Clone, Copy)]
enum BaseFrom<'a> {
    /// A live pane's daemon sent the one in use on its machine.
    Pane(&'a daemon_proto::PaneCapture),
    /// A saved screen is replayed here, against this machine's manifests.
    Here,
}

/// The base a manifest being written was laid over: its name, where that manifest came from, and
/// which machine has it in use.
struct Based {
    id: String,
    source: String,
    here: bool,
}

/// The daemon's capture, out of the response that relayed it.
pub(crate) fn capture_in(
    response: &zeno_proto::Response,
) -> Result<daemon_proto::PaneCapture, Trouble> {
    let Some(zeno_proto::response::Payload::PaneCapture(relayed)) = &response.payload else {
        return Err(match &response.payload {
            Some(zeno_proto::response::Payload::Failure(failure)) => {
                Trouble::Refused(failure.reason.clone())
            }
            _ => Trouble::Refused(
                "the window answered a capture with something else; this is likely a bug in \
                 Zeno, so nothing was captured"
                    .into(),
            ),
        });
    };
    daemon_proto::PaneCapture::decode(relayed.capture.as_slice()).map_err(|error| {
        Trouble::Refused(format!(
            "the daemon's capture could not be read ({error}): this CLI and the daemon that \
             holds the pane disagree about its format, so nothing was captured. Run the CLI of \
             the Zeno that runs that daemon."
        ))
    })
}

/// The daemon's capture as a file holds it.
pub(crate) fn saved(capture: &daemon_proto::PaneCapture) -> Capture {
    let foreground = capture.foreground_group.map(|group| Foreground {
        shell: capture.shell,
        group,
        processes: capture
            .processes
            .iter()
            .map(|process| RecordedProcess {
                pid: process.pid,
                name: process.name.clone(),
                argv0: process.argv0.clone(),
                argv: process.argv_known.then(|| process.argv.clone()),
                hint: process.hint.clone(),
            })
            .collect(),
    });
    Capture {
        capture: CAPTURE_FORMAT,
        columns: u16::try_from(capture.columns).ok(),
        rows: u16::try_from(capture.rows).ok(),
        agent: capture.harness.clone().or_else(|| capture.found_agent.clone()),
        screen: capture.screen.clone(),
        typed: Some(capture.typed.clone()),
        title: capture.title.clone(),
        progress: capture.progress.clone(),
        foreground,
    }
}

/// Writes a capture where `pane capture` was told to, readable only by its owner since a screen
/// can hold a secret, or to `out` for none. Says what it wrote.
pub(crate) fn write(
    capture: &Capture,
    pane: &str,
    path: Option<&Path>,
    json: bool,
    out: &mut impl Write,
) -> Result<String, Trouble> {
    let mut text = serde_json::to_string_pretty(capture)
        .map_err(|error| Trouble::Refused(format!("the capture could not be written: {error}")))?;
    text.push('\n');
    let Some(path) = path else {
        out.write_all(text.as_bytes()).map_err(|error| {
            Trouble::Refused(format!("the capture could not be written: {error}"))
        })?;
        return Ok(String::new());
    };
    write_private(path, text.as_bytes()).map_err(|error| {
        Trouble::Refused(format!(
            "the capture of {pane} could not be written to {}: {error}. Check that its \
             directory exists and can be written to.",
            path.display()
        ))
    })?;
    let rows = capture.screen.lines().count();
    Ok(if json {
        json!({ "pane": pane, "path": path.display().to_string(), "rows": rows }).to_string()
    } else {
        format!("captured {pane} to {} ({rows} rows)", path.display())
    })
}

/// Writes `bytes` to a file of the owner's alone beside `path`, then renames it over `path`, so a
/// write that fails leaves whatever was there before.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "the path names no file")
    })?;
    let mut partial = name.to_os_string();
    partial.push(format!(".{}.partial", std::process::id()));
    let partial = path.with_file_name(partial);
    let mut file =
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&partial)?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&partial, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

/// Explains a live pane's capture.
pub(crate) fn explain_live(
    pane: &str,
    capture: &daemon_proto::PaneCapture,
    judging: &Judging<'_>,
    json: bool,
) -> Result<String, Trouble> {
    let saved = saved(capture);
    let published = Published {
        agent: capture.harness.clone(),
        state: capture
            .agent_state()
            .as_str_name()
            .trim_start_matches("AGENT_STATE_")
            .to_lowercase(),
        source: source_name(capture.state_source()),
        osc7501: capture
            .program_status
            .iter()
            .map(|status| {
                let state =
                    status.state().as_str_name().trim_start_matches("STATE_").to_lowercase();
                (status.id.clone(), state, status.message.clone())
            })
            .collect(),
    };
    let (judge, identified) = if let Some(draft) = judging.manifest {
        tried(draft, &saved, judging, BaseFrom::Pane(capture))?
    } else {
        let manifest = (!capture.manifest.is_empty())
            .then(|| Manifest::parse(&capture.manifest))
            .transpose()
            .map_err(|error| {
                Trouble::Refused(format!(
                    "the daemon judged {pane} by a manifest this CLI cannot read ({error}): \
                     the daemon is likely newer than this CLI. Run the CLI of the Zeno \
                     that runs that daemon."
                ))
            })?;
        let found = capture.found_agent.as_ref().map(|agent| Identified {
            agent: Agent::new(agent),
            process: capture.found_pid.map(|pid| (pid, capture.found_name.clone())),
            by_hint: capture.found_by_hint,
        });
        (
            manifest.map(|manifest| Judge {
                manifest,
                source: capture.manifest_source.clone(),
                tried: false,
                base: None,
            }),
            found,
        )
    };
    Ok(render(
        &Report {
            label: format!("pane {pane}"),
            capture: &saved,
            judge,
            identified,
            published: Some(published),
        },
        json,
    ))
}

/// Explains a saved screen.
pub(crate) fn explain_saved(
    path: &Path,
    judging: &Judging<'_>,
    json: bool,
) -> Result<String, Trouble> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        Trouble::Refused(format!("{} could not be read: {error}", path.display()))
    })?;
    let capture = Capture::parse(&text).map_err(|error| {
        Trouble::Refused(format!(
            "{} is not a screen `zeno pane detect --screen` can read: {error}. It is the JSON \
             `zeno pane capture` writes; `zeno docs harnesses` describes it.",
            path.display()
        ))
    })?;
    let (judge, identified) = if let Some(draft) = judging.manifest {
        tried(draft, &capture, judging, BaseFrom::Here)?
    } else {
        let manifests = in_use(judging);
        let identified = capture.identify(&manifests);
        let judge = identified.as_ref().and_then(|found| {
            let text = manifests.text(&found.agent)?;
            Some(Judge {
                manifest: Manifest::parse(text).ok()?,
                source: manifests.source(&found.agent)?.to_string(),
                tried: false,
                base: None,
            })
        });
        (judge, identified)
    };
    let label = path.display().to_string();
    Ok(render(&Report { label, capture: &capture, judge, identified, published: None }, json))
}

/// The manifests compiled in, the harness directories and this machine's overrides, as a daemon
/// here would load them.
fn in_use(judging: &Judging<'_>) -> Manifests {
    Manifests::load(&judging.sources()).0
}

/// A manifest file somebody is writing, as it would be in use, and what its names find in the
/// capture's foreground.
///
/// A manifest that extends another is laid over the base in use where the screen is judged: a
/// live pane's machine, which may be another than this one and have its own base, or this one for
/// a saved screen. Whether its names identify the program is asked of the foreground alone, since
/// the agent the pane published is whatever it was before this manifest existed.
fn tried(
    draft: &DraftFile,
    capture: &Capture,
    judging: &Judging<'_>,
    base_from: BaseFrom<'_>,
) -> Result<(Option<Judge>, Option<Identified>), Trouble> {
    let refused = |problem: &str| refused_draft(&draft.path, problem);
    let loading =
        |manifest: Written| Draft { manifest, text: &draft.text, path: &draft.override_path };
    let (manifest, base, judged) = match base_from {
        BaseFrom::Pane(pane_capture) => {
            let (manifest, base) = match draft.base() {
                None => {
                    let manifest = match &draft.written {
                        Written::Plain(manifest) => (**manifest).clone(),
                        Written::Derived(_) => unreachable!("base() returned None"),
                    };
                    (manifest, None)
                }
                Some(named) => {
                    if pane_capture.base_manifest.is_empty() {
                        return Err(refused(&format!(
                            "it extends {named}, and the pane's machine has no manifest for \
                             {named} that could be used, so it cannot be judged as that machine \
                             would use it. `zeno harness list` there says which harnesses it \
                             has; a daemon older than this CLI sends no base at all, and a newer \
                             Zeno there fixes that."
                        )));
                    }
                    let manifest = draft
                        .written
                        .resolve_over(&pane_capture.base_manifest)
                        .map_err(|problem| refused(&problem))?;
                    let source = pane_capture.base_source.clone();
                    (manifest, Some(Based { id: named.to_string(), source, here: false }))
                }
            };
            let mut pane_manifests = Vec::new();
            if !pane_capture.manifest.is_empty() {
                pane_manifests
                    .push((pane_capture.manifest_source.as_str(), pane_capture.manifest.as_str()));
            }
            if !pane_capture.base_manifest.is_empty() {
                pane_manifests
                    .push((pane_capture.base_source.as_str(), pane_capture.base_manifest.as_str()));
            }
            let judged = Manifests::with_pane_manifests_and_draft(
                &pane_manifests,
                loading(Written::Plain(Box::new(manifest.clone()))),
            );
            (manifest, base, judged)
        }
        BaseFrom::Here => {
            let (here, _) =
                Manifests::load_with_draft(&judging.sources(), loading(draft.written.clone()));
            let (manifest, base) = match draft.base() {
                None => {
                    let (manifest, _) = here
                        .resolve_written(&draft.written)
                        .map_err(|problem| refused(&problem))?;
                    (manifest, None)
                }
                Some(named) => {
                    let (manifest, _) = here
                        .resolve_written(&draft.written)
                        .map_err(|problem| refused(&problem))?;
                    let source = here
                        .extended(named)
                        .and_then(|agent| here.source(&agent).map(ToString::to_string))
                        .unwrap_or_default();
                    (manifest, Some(Based { id: named.to_string(), source, here: true }))
                }
            };
            let (judged, _) = Manifests::load_with_draft(
                &judging.sources(),
                loading(Written::Plain(Box::new(manifest.clone()))),
            );
            (manifest, base, judged)
        }
    };
    let identified = capture.identify_in_foreground(&judged);
    let source = format!("{} (not yet in use)", draft.path.display());
    Ok((Some(Judge { manifest, source, tried: true, base }), identified))
}

/// What the pane's record publishes, for a live pane.
struct Published {
    agent: Option<String>,
    state: String,
    source: &'static str,
    /// Each OSC 7501 record: its id, state and message.
    osc7501: Vec<(String, String, String)>,
}

struct Judge {
    manifest: Manifest,
    /// Where it came from, in words.
    source: String,
    /// A manifest named on the command line rather than the one in use.
    tried: bool,
    /// For a manifest named on the command line that extends another, the base it was laid over.
    base: Option<Based>,
}

struct Report<'a> {
    label: String,
    capture: &'a Capture,
    judge: Option<Judge>,
    identified: Option<Identified>,
    published: Option<Published>,
}

/// Whether `judge`'s names pick out a process in the recorded foreground, as opposed to the
/// capture only naming its agent.
fn identifies(report: &Report<'_>, judge: &Judge) -> bool {
    report
        .identified
        .as_ref()
        .is_some_and(|found| found.process.is_some() && found.agent.id() == judge.manifest.id())
}

fn source_name(source: daemon_proto::StateSource) -> &'static str {
    match source {
        daemon_proto::StateSource::Hook => "hook",
        daemon_proto::StateSource::Screen => "screen",
        daemon_proto::StateSource::Process => "process",
        daemon_proto::StateSource::Osc7501 => "osc7501",
        daemon_proto::StateSource::Osc133 => "osc133",
        daemon_proto::StateSource::Unspecified => "",
    }
}

fn render(report: &Report<'_>, json: bool) -> String {
    let explanation = report.judge.as_ref().map(|judge| report.capture.explain(&judge.manifest));
    if json {
        as_json(report, explanation.as_ref()).to_string()
    } else {
        as_text(report, explanation.as_ref())
    }
}

/// The prompt, as `pane detect` says it: none, empty, or what it holds, and whether it was read
/// while the agent works.
fn prompt_of(explanation: &Explanation) -> Option<(&Prompt, bool)> {
    explanation
        .prompt
        .as_ref()
        .map(|prompt| (prompt, false))
        .or_else(|| explanation.prompt_at_work.as_ref().map(|prompt| (prompt, true)))
}

fn as_json(report: &Report<'_>, explanation: Option<&Explanation>) -> Value {
    let identified = report.identified.as_ref();
    let mut answer = json!({
        "from": report.label,
        "agent": identified.map(|found| found.agent.id().to_string()),
        "process": identified.and_then(|found| {
            let (pid, name) = found.process.as_ref()?;
            Some(json!({ "pid": pid, "name": name, "byHint": found.by_hint }))
        }),
        "manifest": report.judge.as_ref().map(|judge| judge.source.clone()),
    });
    if let Some(judge) = report.judge.as_ref().filter(|judge| judge.tried) {
        answer["identifies"] = json!(identifies(report, judge));
        if let Some(base) = &judge.base {
            answer["base"] = json!({
                "id": base.id,
                "source": base.source,
                "machine": if base.here { "here" } else { "pane" },
            });
        }
    }
    if let Some(published) = &report.published {
        answer["published"] = json!({
            "agent": published.agent,
            "state": published.state,
            "source": published.source,
            "osc7501": published.osc7501.iter().map(|(id, state, message)| {
                json!({ "id": id, "state": state, "message": message })
            }).collect::<Vec<_>>(),
        });
    }
    let Some(explanation) = explanation else {
        answer["state"] = json!("unknown");
        return answer;
    };
    let detection = &explanation.detection;
    answer["state"] = json!(detection.state.as_str());
    answer["rule"] = json!(detection.rule);
    answer["visible"] = json!(detection.visible);
    answer["skipStateUpdate"] = json!(detection.skip_state_update);
    answer["titleRead"] = json!(explanation.pass == Pass::WithOsc);
    answer["waiting"] = json!(detection.waiting);
    answer["prompt"] = match prompt_of(explanation) {
        None => Value::Null,
        Some((Prompt::Empty, at_work)) => json!({ "holds": "", "whileWorking": at_work }),
        Some((Prompt::Holds(text), at_work)) => json!({ "holds": text, "whileWorking": at_work }),
    };
    answer["rules"] = explanation
        .rules
        .iter()
        .enumerate()
        .map(|(at, rule)| {
            json!({
                "id": rule.id,
                "state": rule.state.as_str(),
                "priority": rule.priority,
                "region": rule.region,
                "matched": rule.matched,
                "decided": explanation.decided == Some(at),
                "waiting": rule.waiting,
            })
        })
        .collect();
    answer["regions"] = explanation
        .regions
        .iter()
        .map(|region| json!({ "name": region.name, "text": region.text }))
        .collect();
    answer
}

fn as_text(report: &Report<'_>, explanation: Option<&Explanation>) -> String {
    let mut lines = vec![report.label.clone()];
    let mut field = |name: &str, value: String| lines.push(format!("  {name:<10} {value}"));
    field(
        "agent",
        match &report.identified {
            None if report.capture.foreground.is_none() => {
                "none: the screen names no agent and records no foreground".to_string()
            }
            None => "none found in the foreground".to_string(),
            Some(found) => match &found.process {
                None => format!("{}, as the screen names it", found.agent),
                Some((pid, name)) => {
                    let by = if found.by_hint { "its ZENO_AGENT" } else { "its name" };
                    format!("{}, found as process {pid} ({name}) by {by}", found.agent)
                }
            },
        },
    );
    if let Some(judge) = &report.judge {
        let mut source = judge.source.clone();
        if judge.tried && !identifies(report, judge) {
            let _ = write!(
                source,
                "; its names do not identify this foreground as {}, so its rules are read anyway",
                judge.manifest.id()
            );
        }
        field("manifest", source);
        if let Some(base) = &judge.base {
            let machine = if base.here { "this machine" } else { "the pane's machine" };
            field("extends", format!("{}, as {machine} has it: {}", base.id, base.source));
        }
    }
    if let Some(published) = &report.published {
        let agent = published.agent.as_deref().unwrap_or("no agent");
        let from = if published.source.is_empty() {
            String::new()
        } else {
            format!(", from the {}", published.source)
        };
        field("published", format!("{agent} {}{from}", published.state));
        for (id, state, message) in &published.osc7501 {
            let record = if id.is_empty() { String::new() } else { format!(" {id}") };
            let message = if message.is_empty() { String::new() } else { format!(": {message}") };
            field("osc 7501", format!("{state}{record}{message}"));
        }
    }
    let Some(explanation) = explanation else {
        field(
            "screen",
            "unknown: no manifest to read it with; name one with --manifest".to_string(),
        );
        return lines.join("\n");
    };
    let detection = &explanation.detection;
    let mut screen = match &detection.rule {
        Some(rule) => format!("{}, by rule {rule}", detection.state),
        None => format!("{}, as a known agent matching no rule is", detection.state),
    };
    if detection.visible {
        screen.push_str(" (visible)");
    }
    if detection.skip_state_update {
        screen.push_str(" (a screen to wait out)");
    }
    if explanation.pass == Pass::ScreenAlone {
        screen.push_str(", read without the title or progress");
    }
    field("screen", screen);
    if let Some(waiting) = &detection.waiting {
        field("waiting", waiting.clone());
    }
    field(
        "prompt",
        match prompt_of(explanation) {
            None => "not read: no rule finds it on this screen".to_string(),
            Some((Prompt::Empty, at_work)) => format!("empty{}", while_working(at_work)),
            Some((Prompt::Holds(text), at_work)) => {
                format!("holds {text:?}{}", while_working(at_work))
            }
        },
    );
    if !explanation.draft_rows.is_empty() {
        let rows = explanation.draft_rows.iter().map(usize::to_string).collect::<Vec<_>>();
        field("draft rows", rows.join(", "));
    }
    rules_and_regions(&mut lines, explanation);
    lines.join("\n")
}

/// Each rule with whether it matched, then the text of each region the rules read.
fn rules_and_regions(lines: &mut Vec<String>, explanation: &Explanation) {
    lines.push(String::new());
    lines.push("  rules".to_string());
    let width = explanation.rules.iter().map(|rule| rule.id.chars().count()).max().unwrap_or(0);
    for (at, rule) in explanation.rules.iter().enumerate() {
        let mark = if rule.matched { "✓" } else { "✗" };
        let decided = if explanation.decided == Some(at) { "  ← decided" } else { "" };
        let kind = if rule.waiting.is_some() { "waiting" } else { rule.state.as_str() };
        lines.push(format!(
            "    {mark} {:<width$}  {kind:<8} priority {:<4} {}{decided}",
            rule.id, rule.priority, rule.region
        ));
    }
    lines.push(String::new());
    lines.push("  regions".to_string());
    for region in &explanation.regions {
        lines.push(format!("    {}", region.name));
        if region.text.is_empty() {
            lines.push("      (empty)".to_string());
        }
        for line in region.text.lines() {
            lines.push(format!("      │{line}"));
        }
    }
}

fn while_working(at_work: bool) -> &'static str {
    if at_work { ", read while it works" } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_pane_manifest_check_does_not_identify_foreground_against_local_layers() {
        let dir = std::env::temp_dir().join(format!("zeno-detect-remote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let local_harnesses = dir.join("harnesses/local-only");
        std::fs::create_dir_all(&local_harnesses).unwrap();
        // A local harness that matches the remote pane's foreground process `remote-tool`.
        std::fs::write(
            local_harnesses.join("manifest.toml"),
            "id = \"local-only\"\naliases = [\"remote-tool\"]\n\
             [[rules]]\nid = \"idle\"\nstate = \"idle\"\npriority = 10\n\
             region = \"whole_recent\"\ncontains = [\"$\"]\n",
        )
        .unwrap();
        let draft_path = dir.join("other.toml");
        std::fs::write(
            &draft_path,
            "id = \"other\"\naliases = [\"other-tool\"]\n\
             [[rules]]\nid = \"idle\"\nstate = \"idle\"\npriority = 10\n\
             region = \"whole_recent\"\ncontains = [\"$\"]\n",
        )
        .unwrap();
        let draft = DraftFile::read(&draft_path).unwrap();
        let pane_capture = daemon_proto::PaneCapture {
            columns: 80,
            rows: 24,
            screen: "$ \n".into(),
            shell: 10,
            foreground_group: Some(20),
            processes: vec![daemon_proto::CapturedProcess {
                pid: 20,
                name: "remote-tool".into(),
                argv0: Some("remote-tool".into()),
                argv_known: true,
                argv: vec!["remote-tool".into()],
                hint: None,
            }],
            ..daemon_proto::PaneCapture::default()
        };
        let capture = saved(&pane_capture);
        let judging = Judging {
            manifest: Some(&draft),
            overrides: None,
            directories: crate::harness::HarnessDirectories {
                shipped: None,
                packages: Vec::new(),
                synced: None,
                harnesses: Some(dir.join("harnesses")),
            },
        };
        let (_, identified) =
            tried(&draft, &capture, &judging, BaseFrom::Pane(&pane_capture)).unwrap();
        assert!(
            identified.is_none(),
            "local harness layer hijacked remote foreground identification: {identified:?}"
        );
        // When the pane's capture carries its own machine's manifest, identification uses that.
        let mut with_remote = pane_capture.clone();
        with_remote.manifest = "id = \"remote-only\"\naliases = [\"remote-tool\"]\n\
             [[rules]]\nid = \"idle\"\nstate = \"idle\"\npriority = 10\n\
             region = \"whole_recent\"\ncontains = [\"$\"]\n"
            .into();
        let (_, identified) =
            tried(&draft, &capture, &judging, BaseFrom::Pane(&with_remote)).unwrap();
        assert_eq!(identified.as_ref().map(|a| a.agent.id()), Some("remote-only"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
