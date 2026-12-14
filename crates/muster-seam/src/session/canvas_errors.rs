//! What a canvas's web view reports of its page's script errors, on its way to the daemon that
//! owns the canvas.
//!
//! The errors are a page's own words, so they are data and nothing here reads them. Whether the
//! pane has a page that runs scripts at all is read from the mirror, whatever the shell that
//! forwarded the report believed, and the daemon checks again.

use std::sync::Arc;

use muster_core::canvas::{CanvasKind, ScriptErrors};
use muster_core::composition::DaemonId;
use muster_core::diagnostics::poison;
use muster_core::intent::Refusal;
use muster_core::mirror::backend::PaneId;

use super::SESSION;

pub(crate) fn report(
    daemon: &DaemonId,
    pane: &PaneId,
    revision: u64,
    errors: Option<ScriptErrors>,
) -> Result<(), Refusal> {
    let channel = {
        let session = poison::lock(&SESSION, "session");
        let Some(backend) = session.backends.get(daemon) else {
            return Err(Refusal::Declined(format!("{daemon} is no longer attached")));
        };
        let mirror = poison::lock(&backend.mirror, "mirror");
        let Some(found) = mirror.pane(pane) else {
            return Err(Refusal::Declined(format!("no pane called {pane}")));
        };
        if !found.kind.canvas().is_some_and(|canvas| canvas.info.kind == CanvasKind::Html) {
            return Err(Refusal::Declined(format!("pane {pane} is not an HTML canvas")));
        }
        Arc::clone(&backend.channel)
    };
    channel.report_canvas_script_errors(pane, revision, errors.map(ScriptErrors::held))
}
