//! Files dragged out of a pane that holds rows, and files dropped on a pane whose type takes them.

use zeno_core::file_ref::{FileRef, normalized};
use zeno_daemon_proto::answer::Detail;
use zeno_daemon_proto::{RowFile, pane_request};

use crate::effects;
use crate::session::{Reply, Shared};

/// Which file a row stands for.
pub(crate) fn file_at(shared: &Shared, asked: &pane_request::FileAt) -> Reply {
    let view = match shared.lock().find_pane(&asked.pane) {
        Ok(pane) => pane.view.clone(),
        Err(refused) => return refused,
    };
    let row = u16::try_from(asked.row).ok();
    let file = view.zip(row).and_then(|(view, row)| view.file_at(row)).map(Into::into);
    Reply { detail: Some(Box::new(Detail::RowFile(RowFile { file }))), ..Reply::done() }
}

pub(crate) fn drop_files(shared: &Shared, asked: pane_request::DropFiles) -> Reply {
    let pane_request::DropFiles { pane, files, row, col } = asked;
    let (view, daemon) = {
        let session = shared.lock();
        match session.find_pane(&pane) {
            Ok(found) => {
                let view = found.view.clone().filter(|_| found.record.takes_drops);
                (view, session.overlay_daemon().to_string())
            }
            Err(refused) => return refused,
        }
    };
    let Some(view) = view else {
        return Reply::refused(format!("the type of pane {pane} takes no files"));
    };
    let mut files: Vec<FileRef> = files.into_iter().map(FileRef::from).collect();
    if let Some(file) = files.iter().find(|file| !file.path.starts_with('/')) {
        return Reply::refused(format!("a dropped file's path is not absolute: {:?}", file.path));
    }
    // This machine knows its own name better than the app, which has only the one in its settings.
    let mut own = None;
    for file in &mut files {
        file.path = normalized(&file.path);
        if file.daemon == daemon {
            file.machine.clone_from(own.get_or_insert_with(effects::machine_name));
        }
    }
    let cell = |at: Option<u32>| at.and_then(|at| u16::try_from(at).ok());
    match view.drop_files(files, cell(row).zip(cell(col))) {
        Ok(()) => Reply::done(),
        Err(why) => Reply::refused(why),
    }
}
