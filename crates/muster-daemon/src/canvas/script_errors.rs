//! What a window reports of an HTML canvas page's script errors (`ReportCanvasScriptErrors`).
//!
//! The report is a page's own words, passed on by the window that drew it, so it is held to
//! `ScriptErrors::held` here whatever the window already cut. It lives in memory beside the
//! canvas and nowhere else: the window reports again whenever it draws the page.

use muster_daemon_proto as proto;

use crate::session::{Reply, Shared};

pub(crate) fn report(shared: &Shared, asked: proto::ReportCanvasScriptErrors) -> Reply {
    let (canvas, current_revision) = {
        let session = shared.lock();
        let (serial, canvas) = match session.canvas_target(&asked.pane) {
            Ok(target) => target,
            Err(refused) => return refused.reply,
        };
        let record = match session.canvas_record(&asked.pane, serial) {
            Ok(record) => record,
            Err(refused) => return refused,
        };
        if record.kind() != proto::CanvasKind::Html {
            return Reply::refused(format!("pane {} is not an HTML canvas", asked.pane));
        }
        (canvas, record.revision)
    };
    // A report on a page that has been replaced: nothing to keep, and nothing its sender did
    // wrong, since the write that replaced the page can pass the report on its way here.
    if asked.revision == current_revision {
        let held = asked.script_errors.map(|errors| {
            proto::canvas::encode_script_errors(proto::canvas::decode_script_errors(errors))
        });
        canvas.report_script_errors(asked.revision, held);
    }
    Reply::done()
}
