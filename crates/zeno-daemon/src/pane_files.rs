//! Files dragged out of a pane that holds rows.

use zeno_daemon_proto::answer::Detail;
use zeno_daemon_proto::{RowFile, pane_request};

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
