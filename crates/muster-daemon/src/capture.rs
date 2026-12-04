//! A pane's screen as its agent detection reads it, taken because somebody asked by name
//! (`PaneRequest.Capture`).
//!
//! This answers with facts and leaves the explaining to whoever asked: the CLI runs the
//! manifest sent here over the screen sent here with muster-detect's own evaluator, so what it
//! prints is what detection decides, and a saved capture replays the same way with no daemon.

use std::sync::Arc;

use muster_core::diagnostics::log;
use muster_core::fields;
use muster_daemon_proto as proto;
use muster_detect::{Agent, Processes, System};

use crate::detect::Detecting;
use crate::pane::PaneIo;
use crate::session::Reply;
use proto::answer::Detail;

/// A `pane.capture` whose pane has been found, to take with the session unlocked: listing a
/// foreground's processes asks the kernel about each one.
#[derive(Debug)]
pub(crate) struct Capturing {
    pub(crate) io: Arc<PaneIo>,
    pub(crate) detecting: Arc<Detecting>,
    /// What the pane's record publishes, copied while the session was held.
    pub(crate) agent: Option<String>,
    pub(crate) agent_state: proto::AgentState,
    pub(crate) state_source: proto::StateSource,
    pub(crate) program_status: Vec<proto::ProgramStatus>,
    /// A harness whose manifest in use here goes with the capture, for a manifest being written
    /// that extends it.
    pub(crate) base: Option<String>,
}

impl Capturing {
    pub(crate) fn capture(&self) -> Reply {
        // One moment of the pane: detection's own text of the screen, the title it reads and the
        // OSC 9 payload that came with the output, all under the pane's lock.
        let (screen, grid, title, progress, columns, rows) = {
            let screen = self.io.screen();
            let terminal = screen.terminal();
            let (columns, rows) = (terminal.columns(), terminal.rows());
            (
                muster_detect::screen_text(&terminal.text(0, rows.saturating_sub(1))),
                terminal.viewport(columns, rows),
                screen.detected_title(),
                screen.progress().to_string(),
                columns,
                rows,
            )
        };
        let (_, typed) = crate::messages::views(&grid);
        let shell = self.io.shell().and_then(|pid| u32::try_from(pid).ok()).unwrap_or(0);
        let group = self.io.foreground_group().and_then(|group| u32::try_from(group).ok());
        let processes = group
            .and_then(|group| System.job(shell, group))
            .map(|job| job.processes)
            .unwrap_or_default();
        let processes: Vec<proto::CapturedProcess> = processes
            .into_iter()
            .map(|process| proto::CapturedProcess {
                hint: System.agent_hint(process.pid),
                pid: process.pid,
                name: process.name,
                argv0: process.argv0,
                argv_known: process.argv.is_some(),
                argv: process.argv.unwrap_or_default(),
            })
            .collect();
        let manifests = self.detecting.manifests();
        let found = manifests
            .as_deref()
            .map(|manifests| muster_detect::probe(shell, group, &System, manifests));
        let found_agent = found.as_ref().and_then(|found| found.agent.clone());
        let found_by_hint =
            manifests.as_deref().zip(found.as_ref()).is_some_and(|(manifests, found)| {
                let hinted = found
                    .pid
                    .and_then(|pid| System.agent_hint(pid))
                    .and_then(|hint| manifests.agent_named(&hint));
                hinted.is_some() && hinted == found.agent
            });
        let judged_by = self.agent.as_deref().map(Agent::new).or_else(|| found_agent.clone());
        let (manifest, manifest_source) = manifests
            .as_deref()
            .zip(judged_by.as_ref())
            .and_then(|(manifests, agent)| {
                Some((manifests.text(agent)?.to_string(), manifests.source(agent)?.to_string()))
            })
            .unwrap_or_default();
        let (base_manifest, base_source) = manifests
            .as_deref()
            .zip(self.base.as_deref())
            .and_then(|(manifests, base)| {
                let agent = manifests.agent_named(base)?;
                Some((manifests.text(&agent)?.to_string(), manifests.source(&agent)?.to_string()))
            })
            .unwrap_or_default();
        log::info(
            "daemon.pane.captured",
            fields! {
                "serial" => self.io.serial,
                "rows" => grid.rows.len(),
                "bytes" => screen.len(),
                "processes" => processes.len(),
            },
        );
        let capture = proto::PaneCapture {
            columns: columns.into(),
            rows: rows.into(),
            screen,
            typed,
            title,
            progress,
            shell,
            foreground_group: group,
            processes,
            found_agent: found_agent.map(|agent| agent.id().to_string()),
            found_pid: found.as_ref().and_then(|found| found.pid),
            found_name: found.and_then(|found| found.process_name).unwrap_or_default(),
            found_by_hint,
            agent: self.agent.clone(),
            agent_state: self.agent_state.into(),
            state_source: self.state_source.into(),
            program_status: self.program_status.clone(),
            manifest,
            manifest_source,
            base_manifest,
            base_source,
        };
        Reply { detail: Some(Box::new(Detail::Capture(capture))), ..Reply::done() }
    }
}
