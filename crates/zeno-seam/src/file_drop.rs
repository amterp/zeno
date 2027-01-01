//! Files dropped on a terminal pane, from the Finder or dragged out of a pane. Their escaped paths
//! are pasted into it, and a file on another machine than the pane's is copied there first.
//!
//! A copy goes to `daemon.drops/drop-<random>/<file name>` over there, `daemon.sock` being the
//! daemon's socket (`install::drops_directory`), beside the cache image paste keeps
//! (`daemon.images`): each item keeps its name in a fresh private directory, so two drops of
//! `report.pdf` never meet and nothing of the person's is written over. The daemon over there
//! removes what is older than a week. This machine's daemon makes the copy (`zeno-daemon`'s
//! `copies` module), and what is typed meanwhile is held until it has arrived, as it is behind a
//! pasted image.

use std::net::Shutdown;
use std::path::Path;
use std::sync::{Arc, Mutex};

use zeno_core::PaneKey;
use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::input::dropped::dropped_paths;
use zeno_core::input::{ImageCancellation, ImagePasteError, InputEvent, InputSink};
use zeno_core::mirror::backend::PaneId;
use zeno_core::names::{Mint, Minter};
use zeno_daemon_proto as daemon_proto;

use crate::copies;
use crate::ffi;
use crate::pane_file;
use crate::proto::{self, Event, Response, event};
use crate::session::machine_links::NotCopied;
use crate::session::{self, WindowId};

pub(crate) fn drop_files(window: WindowId, dropped: &proto::DropFiles) -> Response {
    let named = PaneKey::new(&DaemonId::new(&dropped.daemon_id), &PaneId::new(&dropped.pane_id));
    let destination = match session::image_destination(window, Some(named)) {
        Ok(Some(destination)) => destination,
        Ok(None) => return Response::failure("the pane the files were dropped on is gone"),
        Err(why) => return Response::failure(why),
    };
    if let Some(path) = dropped.paths.iter().find(|path| !Path::new(path).is_absolute()) {
        return Response::failure(format!("a dropped file's path is not absolute: {path:?}"));
    }
    let key = destination.key.clone();
    let machine = if destination.remote { key.daemon.to_string() } else { String::new() };
    let from_finder = dropped
        .paths
        .iter()
        .map(|path| proto::PaneFile { path: path.clone(), ..proto::PaneFile::default() });
    let files: Vec<proto::PaneFile> = from_finder.chain(dropped.files.iter().cloned()).collect();
    if files.iter().all(|file| file.machine == machine) {
        let paths: Vec<String> = files.into_iter().map(|file| file.path).collect();
        let text = match dropped_paths(&paths) {
            Ok(text) => text,
            Err(why) => return Response::failure(why),
        };
        return match destination.input.send(&key.pane, InputEvent::Paste { text, confirmed: false })
        {
            Ok(()) => Response::ok(),
            Err(why) => Response::failure(format!("the dropped paths were not sent: {why}")),
        };
    }
    if destination.instance.is_none() {
        return Response::failure("the pane's daemon is disconnected; nothing was copied");
    }
    let window = session::window_name(window);
    // Held from before the hold begins until its start is announced, so that a hold ended at once
    // - its pane closing, its daemon replaced - announces its end after its start, as image
    // paste does.
    let status = Arc::new(Mutex::new(()));
    let beginning = poison::lock(&status, "file drop status");
    let finishing = Arc::clone(&status);
    let finished_window = window.clone();
    let finished_key = key.clone();
    let upload =
        match destination.input.begin(&key.pane, destination.reopened_after, move |result| {
            let _status = poison::lock(&finishing, "file drop status");
            let error = match result {
                Err(ImagePasteError::Failed(why)) => why,
                Ok(()) | Err(ImagePasteError::Canceled) => String::new(),
            };
            changed(&finished_window, &finished_key, false, error);
        }) {
            Ok(upload) => upload,
            Err(why) => return Response::failure(why),
        };
    changed(&window, &key, true, String::new());
    drop(beginning);
    let input = destination.input.clone();
    let worker_key = key.clone();
    let to = daemon_proto::CopyPlace {
        expected_daemon_socket: destination.remote.then(|| destination.socket.clone()),
        machine,
        path: String::new(),
    };
    let spawned = std::thread::Builder::new().name("file drop".into()).spawn(move || {
        let result = copy_to(to, &files, &upload.cancellation);
        log::info(
            "file_drop.finished",
            fields! {
                "daemon" => worker_key.daemon.to_string(),
                "pane" => worker_key.pane.to_string(),
                "files" => files.len(),
                "copied" => result.is_ok(),
            },
        );
        if let Err(ImagePasteError::Failed(why)) = &result {
            log::warn(
                "file_drop.failed",
                fields! {
                    "daemon" => worker_key.daemon.to_string(),
                    "pane" => worker_key.pane.to_string(),
                    "why" => why.as_str(),
                    "impact" => "the dropped files were not copied and no path was typed",
                    "check" => "whether the pane's SSH link is up (`zeno window`), and space \
                                in the daemon's directory on that machine",
                },
            );
        }
        input.finish(
            &worker_key.pane,
            upload.id,
            result.and_then(|paths| dropped_paths(&paths).map_err(Into::into)),
        );
    });
    if let Err(error) = spawned {
        destination.input.finish(
            &key.pane,
            upload.id,
            Err(format!("could not start copying the dropped files: {error}").into()),
        );
    }
    Response::ok()
}

/// Copies each file that is not on `to`'s machine to a private folder there, and hands back where
/// every one is on it.
///
/// Only over the links the pane and the files were reached through: a reload that points a
/// machine's name at another one in the meantime must not send that machine the person's files.
fn copy_to(
    to: daemon_proto::CopyPlace,
    files: &[proto::PaneFile],
    cancellation: &Arc<ImageCancellation>,
) -> Result<Vec<String>, ImagePasteError> {
    let is_there = |file: &proto::PaneFile| file.machine == to.machine;
    let sources = files.iter().filter(|file| !is_there(file)).map(pane_file::place).collect();
    let there: Vec<Option<String>> =
        files.iter().map(|file| is_there(file).then(|| file.path.clone())).collect();
    let asked = daemon_proto::RunCopy {
        id: Minter::new(Mint::Drawn).pane().to_string(),
        sources,
        target: Some(daemon_proto::run_copy::Target::Drops(to)),
    };
    let copied = copies::run(asked, |asking| {
        cancellation.on_cancel(move || {
            let _ = asking.shutdown(Shutdown::Both);
        });
    });
    if cancellation.is_canceled() {
        return Err(ImagePasteError::Canceled);
    }
    let copied = copied.map_err(|why| match why {
        NotCopied::Canceled => ImagePasteError::Canceled,
        NotCopied::Failed(why) => format!("could not copy the files: {why}").into(),
    })?;
    let mut copied = copied.into_iter();
    Ok(there.into_iter().filter_map(|path| path.or_else(|| copied.next())).collect())
}

fn changed(window: &str, key: &PaneKey, copying: bool, error: String) {
    ffi::emit(
        &Event::new(event::Payload::FileDropChanged(proto::FileDropChanged {
            daemon_id: key.daemon.to_string(),
            pane_id: key.pane.to_string(),
            copying,
            error,
        }))
        .for_window(window),
    );
}
