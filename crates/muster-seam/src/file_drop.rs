//! Files dropped from the Finder onto a terminal pane: their escaped paths typed into it, as
//! Ghostty types them, after copying each file to the pane's machine when that is an SSH machine.
//!
//! A copy goes to `daemon.drops/drop-<random>/<file name>` over there, `daemon.sock` being the
//! daemon's socket (`install::drops_directory`), beside the cache image paste keeps
//! (`daemon.images`): the name is the file's own, so a program reading the path sees its
//! extension, and each file gets a fresh private directory, so two drops of
//! `report.pdf` never meet and nothing of the person's is written over. The daemon over there
//! removes what is older than a week (`muster-daemon`'s `drops` module). The copy is `sftp` over
//! the link's master, the way `muster cp` copies, and typing meanwhile waits behind it as it does
//! behind a pasted image.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};

use muster_core::PaneKey;
use muster_core::composition::DaemonId;
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::input::dropped::dropped_paths;
use muster_core::input::{ImageCancellation, ImagePasteError, InputEvent, InputSink};
use muster_core::mirror::backend::PaneId;
use muster_core::names::{Mint, Minter};
use muster_daemon_proto::install::drops_directory;
use muster_ssh::transfer::{sftp, sftp_stoppable, sftp_word};
use muster_ssh::{Remote, quoted};

use crate::ffi;
use crate::proto::{self, Event, Response, event};
use crate::session::{self, WindowId};

/// The most one drop copies to an SSH machine, all of its files together: the size of the cache
/// a pasted image goes to.
const MAX_DROP_BYTES: u64 = 1 << 30;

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
    if !destination.remote {
        let text = match dropped_paths(&dropped.paths) {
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
    let paths = dropped.paths.clone();
    let link_socket = destination.socket.clone();
    // The files are read on the worker too: a stalled network volume must not hold the window.
    let spawned = std::thread::Builder::new().name("file drop".into()).spawn(move || {
        let result = copyable(&paths).and_then(|files| {
            copy_to(&worker_key.daemon, &link_socket, &files, &upload.cancellation)
        });
        log::info(
            "file_drop.finished",
            fields! {
                "daemon" => worker_key.daemon.to_string(),
                "pane" => worker_key.pane.to_string(),
                "files" => paths.len(),
                "copied" => result.is_ok(),
            },
        );
        if let Err(why) = &result {
            log::warn(
                "file_drop.failed",
                fields! {
                    "daemon" => worker_key.daemon.to_string(),
                    "pane" => worker_key.pane.to_string(),
                    "why" => why.as_str(),
                    "impact" => "the dropped files were not copied and no path was typed",
                    "check" => "whether the pane's SSH link is up (`muster window`), and space \
                                in the daemon's directory on that machine",
                },
            );
        }
        input.finish(&worker_key.pane, upload.id, result.and_then(|paths| dropped_paths(&paths)));
    });
    if let Err(error) = spawned {
        destination.input.finish(
            &key.pane,
            upload.id,
            Err(format!("could not start copying the dropped files: {error}")),
        );
    }
    Response::ok()
}

/// A dropped file, and the name its copy keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Copyable {
    path: String,
    name: String,
}

/// The dropped paths as files to copy, or why the drop copies none of them.
fn copyable(paths: &[String]) -> Result<Vec<Copyable>, String> {
    if paths.is_empty() {
        return Err("nothing was dropped".into());
    }
    let mut total_bytes = 0u64;
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let metadata = std::fs::metadata(path)
            .map_err(|error| format!("{} cannot be read: {error}", shown(path)))?;
        if metadata.is_dir() {
            return Err(format!(
                "{} is a folder; only files are copied to an SSH machine",
                shown(path)
            ));
        }
        if !metadata.is_file() {
            return Err(format!("{} is not a regular file", shown(path)));
        }
        total_bytes = total_bytes.saturating_add(metadata.len());
        files.push(Copyable { path: path.clone(), name: copy_name(path)? });
    }
    if total_bytes > MAX_DROP_BYTES {
        return Err(format!(
            "the dropped files come to {} MiB; at most {} MiB is copied to an SSH machine at once",
            total_bytes >> 20,
            MAX_DROP_BYTES >> 20
        ));
    }
    Ok(files)
}

/// The name a dropped file's copy keeps: its own, provided that is one plain name.
fn copy_name(path: &str) -> Result<String, String> {
    let name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{} has no file name", shown(path)))?;
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.chars().any(char::is_control)
    {
        return Err(format!("{}'s name cannot be copied as it is", shown(path)));
    }
    Ok(name.to_string())
}

/// A path for a message, with any control character in it made visible.
fn shown(path: &str) -> String {
    format!("{path:?}")
}

/// Copies `files` to the machine `daemon` runs on, and hands back where each copy is there.
///
/// Only over the link the pane was reached through, `link_socket`: a reload that points the
/// daemon's name at another machine in the meantime must not send that machine the person's
/// files.
fn copy_to(
    daemon: &DaemonId,
    link_socket: &str,
    files: &[Copyable],
    cancellation: &Arc<ImageCancellation>,
) -> Result<Vec<String>, String> {
    const CANCELED: &str = "the copy was canceled";
    if cancellation.is_canceled() {
        return Err(CANCELED.into());
    }
    let link = session::machine_link(daemon)?;
    if link.local_socket != link_socket {
        return Err("the pane's SSH link changed before the copy began; nothing was copied".into());
    }
    if !link.remote_socket.starts_with('/') {
        return Err(format!(
            "the daemon's socket on that machine is not an absolute path: {:?}",
            link.remote_socket
        ));
    }
    let connection = Remote::at_master(link.control_socket);
    let drops = drops_directory(Path::new(&link.remote_socket))
        .to_str()
        .ok_or("the daemon's socket on that machine is not UTF-8")?
        .to_string();
    let mut minter = Minter::new(Mint::Drawn);
    let directories: Vec<String> =
        files.iter().map(|_| format!("{drops}/{}", fresh(&mut minter))).collect();
    connection
        .shell(&place_for(&drops, &directories))
        .map_err(|why| format!("could not make a place for the files on that machine: {why}"))?;
    let copies: Vec<String> = files
        .iter()
        .zip(&directories)
        .map(|(file, directory)| format!("{directory}/{}", file.name))
        .collect();
    let clean_up = || {
        let mut cleanup = String::new();
        for copy in &copies {
            let _ = writeln!(cleanup, "-rm {}", sftp_word(copy));
        }
        for directory in &directories {
            let _ = writeln!(cleanup, "-rmdir {}", sftp_word(directory));
        }
        let _ = sftp(&connection, &cleanup);
    };
    if cancellation.is_canceled() {
        clean_up();
        return Err(CANCELED.into());
    }
    let mut batch = String::new();
    for (file, copy) in files.iter().zip(&copies) {
        let _ = writeln!(batch, "put {} {}", sftp_word(&file.path), sftp_word(copy));
    }
    let transferred = sftp_stoppable(&connection, &batch, |stop| cancellation.on_cancel(stop));
    if let Err(why) = transferred {
        clean_up();
        return Err(if cancellation.is_canceled() {
            CANCELED.into()
        } else {
            format!("could not copy the files: {why}")
        });
    }
    Ok(copies)
}

/// The script that makes each drop's directory, after making sure the directory holding them is a
/// real one this user owns, in a directory nobody else can replace it in: a link or somebody
/// else's directory there, then or later, would send the copies wherever it pointed, or show
/// them to its owner. A parent writable by the user's own group passes, as a umask of 002 makes
/// it.
fn place_for(drops: &str, directories: &[String]) -> String {
    let root = quoted(drops);
    let parent = quoted(Path::new(drops).parent().and_then(Path::to_str).unwrap_or("/"));
    let made = directories.iter().map(|directory| quoted(directory)).collect::<Vec<_>>().join(" ");
    format!(
        "umask 077\n\
         me=\"$(id -u)\"\n\
         if [ -z \"$(find {parent} -maxdepth 0 -type d -user \"$me\" ! -perm -0002 \
         \\( ! -perm -0020 -o -group \"$(id -g)\" \\))\" ]; \
         then echo 'the daemon directory there is writable by other users' >&2; exit 1; fi\n\
         mkdir -p {root} || exit 1\n\
         if [ -L {root} ] || [ -z \"$(find {root} -maxdepth 0 -type d -user \"$me\")\" ]; \
         then echo 'the drops directory is not a directory this user owns' >&2; exit 1; fi\n\
         chmod 700 {root} && mkdir -- {made}\n"
    )
}

/// A directory name no other drop has used. `mkdir` without `-p` makes it, so a name that was
/// somehow taken fails the drop rather than sharing a directory.
fn fresh(minter: &mut Minter) -> String {
    format!("drop-{}", minter.pane())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn placed(parent: &Path) -> std::process::Output {
        let drops = parent.join("daemon.drops");
        let made = drops.join("drop-a").to_string_lossy().into_owned();
        std::process::Command::new("/bin/sh")
            .args(["-c", &place_for(drops.to_str().unwrap(), &[made])])
            .output()
            .unwrap()
    }

    #[test]
    fn drops_are_placed_only_in_a_private_root_nobody_else_can_replace() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = std::env::temp_dir().join(format!("muster-place-{}", std::process::id()));
        let parent = scratch.join("daemon");
        std::fs::create_dir_all(&parent).unwrap();
        let mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };

        mode(&parent, 0o755);
        let first = placed(&parent);
        assert!(first.status.success(), "{first:?}");
        let root = parent.join("daemon.drops");
        assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(root.join("drop-a").is_dir());

        mode(&parent, 0o777);
        let open = placed(&parent);
        assert!(!open.status.success() && !root.join("drop-b").exists(), "{open:?}");

        mode(&parent, 0o755);
        std::fs::rename(&root, scratch.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(scratch.join("elsewhere"), &root).unwrap();
        let linked = placed(&parent);
        assert!(!linked.status.success(), "{linked:?}");
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_copy_keeps_its_files_own_name() {
        assert_eq!(copy_name("/Users/me/Shots/screen shot.png").unwrap(), "screen shot.png");
        assert_eq!(copy_name("/tmp/.env").unwrap(), ".env");
        assert!(copy_name("/").is_err());
        assert!(copy_name("/tmp/a\nb").is_err());
        assert!(copy_name("/tmp/..").is_err());
    }

    #[test]
    fn folders_and_missing_files_are_not_copied() {
        let directory = std::env::temp_dir().join(format!("muster-drop-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("notes.txt");
        std::fs::write(&file, b"hello").unwrap();
        let folder = directory.to_string_lossy().into_owned();
        let file = file.to_string_lossy().into_owned();

        let files = copyable(std::slice::from_ref(&file)).unwrap();
        assert_eq!(files, [Copyable { path: file.clone(), name: "notes.txt".into() }]);
        assert!(copyable(&[file.clone(), folder.clone()]).unwrap_err().contains("is a folder"));
        assert!(copyable(&[format!("{folder}/missing")]).unwrap_err().contains("cannot be read"));
        assert!(copyable(&[]).is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn every_drop_directory_is_new() {
        let mut minter = Minter::new(Mint::Drawn);
        let first = fresh(&mut minter);
        assert_ne!(first, fresh(&mut minter));
        assert!(first.starts_with("drop-"));
    }
}
