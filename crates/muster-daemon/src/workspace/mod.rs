//! The workstation's windows, as the daemon that owns them keeps them.
//!
//! Which window holds each tab, in what order, which tab each shows and where each window
//! sits (Fencil `local-daemon-workspace-state`). Only the local daemon an app hands its SSH
//! configuration to owns one; a daemon reached over SSH holds panes and nothing about windows.
//!
//! The state is changed in memory under [`Workspace`]'s lock and written afterwards, outside
//! it, so that nothing waits on a disk to learn what a window holds.

mod state;
mod store;
mod wire;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_daemon_proto as proto;

pub(crate) use muster_core::composition::Endpoint;
#[cfg(test)]
pub(crate) use state::WindowRecord;
pub(crate) use state::{FloatChange, FloatingBounds, Refused, WindowFloatingEntry, WorkspaceState};
use store::Loaded;
pub(crate) use wire::snapshot;

#[derive(Debug)]
pub(crate) struct Workspace {
    path: PathBuf,
    held: Mutex<Held>,
    /// The bytes the file holds, as far as this daemon knows. Held while writing, so two writers
    /// take turns and each writes the state as it is when its turn comes.
    written: Mutex<Option<Vec<u8>>>,
    /// Set for a handoff: nothing is changed, so what was sent is what this daemon holds.
    frozen: AtomicBool,
}

#[derive(Debug, Default)]
struct Held {
    state: WorkspaceState,
    /// Why the workspace cannot be used, when it cannot: its file is a newer daemon's, or
    /// cannot be read.
    off: Option<String>,
    /// Whether the state came from the daemon this one replaced, so the file is not read.
    adopted: bool,
}

/// Why a change was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotChanged {
    /// The workspace cannot be used at all, for the reason given.
    Off(String),
    /// A daemon is taking this one's place, and holds the state as it was sent.
    HandingOver,
    /// The request left out a part it needs.
    Malformed(String),
    Refused(Refused),
}

impl Workspace {
    pub(crate) fn new(socket: &Path) -> Workspace {
        Workspace {
            path: store::path_for(socket),
            held: Mutex::new(Held::default()),
            written: Mutex::new(None),
            frozen: AtomicBool::new(false),
        }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        poison::lock(&self.held, "daemon.workspace")
    }

    /// Takes the state the daemon this one replaces held, in place of reading the file.
    pub(crate) fn adopt(&self, sent: proto::WorkspaceSnapshot) -> Result<(), String> {
        let state = wire::state(sent).map_err(|why| {
            format!("the workspace it sent is not one this daemon can hold: {why}")
        })?;
        let mut held = self.held();
        held.state = state;
        held.adopted = true;
        Ok(())
    }

    /// Reads the file, unless the daemon this one replaced sent its state. Called once the
    /// daemon serves, when no other daemon writes the file.
    pub(crate) fn start(&self) {
        let mut held = self.held();
        if held.adopted {
            drop(held);
            // The file may be older than what was sent, if the last daemon could not write it.
            self.save();
            return;
        }
        match store::load(&self.path) {
            Loaded::State(state) => held.state = state,
            Loaded::Newer(version) => {
                log::error(
                    "workspace.file_newer",
                    fields! {
                        "path" => self.path.display(),
                        "version" => version,
                        "impact" => "this daemon keeps no windows and refuses every workspace \
                                     request: the file is left as a newer Muster wrote it",
                        "check" => "which Muster wrote the file, and run that one or newer",
                    },
                );
                held.off = Some(format!(
                    "this daemon's workspace was written by a newer Muster (format {version}, \
                     and this one reads up to {}): update Muster to use it",
                    store::SCHEMA_VERSION
                ));
            }
            Loaded::Corrupt(why) => {
                let aside = crate::persist::move_aside(&self.path, "corrupt");
                log::error(
                    "workspace.file_corrupt",
                    fields! {
                        "path" => self.path.display(),
                        "error" => why,
                        "moved_to" => aside.as_ref().map_or_else(
                            |error| format!("nowhere: {error}"),
                            |aside| aside.display().to_string(),
                        ),
                        "impact" => "which window held each tab, their order and each window's \
                                     frame are forgotten; the panes themselves are untouched, \
                                     and the file was moved aside for a person to read",
                        "check" => "the moved file, and whether something other than this \
                                    daemon wrote it",
                    },
                );
                if let Err(error) = aside {
                    held.off = Some(format!(
                        "this daemon's workspace file, {}, is damaged and could not be moved \
                         aside: {error}",
                        self.path.display()
                    ));
                }
            }
            Loaded::Unreadable(why) => {
                log::error(
                    "workspace.file_unreadable",
                    fields! {
                        "path" => self.path.display(),
                        "error" => &why,
                        "impact" => "this daemon keeps no windows and refuses every workspace \
                                     request, so that it never writes over a file it could not \
                                     read",
                        "check" => "the file's permissions and the disk it is on, then restart \
                                    the daemon",
                    },
                );
                held.off = Some(format!(
                    "this daemon's workspace file, {}, could not be read: {why}",
                    self.path.display()
                ));
            }
        }
    }

    /// The state as it is now, or why there is none to give.
    pub(crate) fn now(&self) -> Result<WorkspaceState, String> {
        let held = self.held();
        match &held.off {
            Some(off) => Err(off.clone()),
            None => Ok(held.state.clone()),
        }
    }

    /// Makes one change in memory. Gives the state after it when the change altered anything,
    /// which the caller then has [`Workspace::save`] write once it holds no lock.
    pub(crate) fn change(
        &self,
        make: impl FnOnce(&mut WorkspaceState) -> Result<bool, Refused>,
    ) -> Result<Option<WorkspaceState>, NotChanged> {
        let mut held = self.held();
        if let Some(off) = &held.off {
            return Err(NotChanged::Off(off.clone()));
        }
        // Asked with the state held: a handoff freezes under that lock, so a change let through
        // here is in the state it sends.
        if self.frozen.load(Ordering::SeqCst) {
            return Err(NotChanged::HandingOver);
        }
        let changed = make(&mut held.state).map_err(NotChanged::Refused)?;
        Ok(changed.then(|| held.state.clone()))
    }

    /// Makes the change a request asks for. `at_ms` is now, in milliseconds since the epoch, and
    /// `socket` is where this daemon serves.
    pub(crate) fn apply(
        &self,
        ask: proto::workspace_request::Ask,
        at_ms: i64,
        socket: &str,
    ) -> Result<Option<WorkspaceState>, NotChanged> {
        use proto::workspace_request::Ask;
        let window = |name: String| muster_core::composition::WindowName::new(name);
        let tab = |name: String| muster_core::mirror::backend::TabId::new(name);
        match ask {
            Ask::Get(_) => Ok(None),
            Ask::PutWindow(put) => {
                let record = put
                    .window
                    .ok_or_else(|| "the request names no window to put".to_string())
                    .and_then(wire::read_window)
                    .map_err(NotChanged::Malformed)?;
                self.change(|state| state.put_window(record))
            }
            Ask::RemoveWindow(remove) => {
                self.change(|state| state.remove_window(&window(remove.window_id)))
            }
            Ask::MoveTab(moved) => {
                let before = moved.before.map(tab);
                self.change(|state| {
                    state.move_tab(&tab(moved.tab), &window(moved.window_id), before.as_ref())
                })
            }
            Ask::FocusWindow(focus) => {
                self.change(|state| state.focus_window(&window(focus.window_id), at_ms))
            }
            Ask::PutShared(shared) => {
                let daemons = shared
                    .daemons
                    .into_iter()
                    .map(wire::read_daemon)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(NotChanged::Malformed)?;
                let font_sizes = wire::read_font_sizes(shared.font_sizes);
                let removed = wire::read_removed(shared.removed);
                let departed = wire::read_departed(shared.departed_parts);
                self.change(|state| {
                    state.put_shared(socket, daemons, font_sizes, removed, departed)
                })
            }
            Ask::ClaimUnheld(claim) => {
                let tabs = claim.tabs.into_iter().map(wire::read_tab).collect();
                let named = claim.window_id.map(window);
                self.change(|state| state.claim_unheld(tabs, named.as_ref()))
            }
            Ask::ReportDisplays(report) => {
                let displays = report
                    .displays
                    .into_iter()
                    .map(wire::read_display)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(NotChanged::Malformed)?;
                self.change(|state| state.set_displays(displays))
            }
            Ask::ShowTab(show) => {
                self.change(|state| state.show_tab(&window(show.window_id), &tab(show.tab)))
            }
            Ask::PutTab(put) => {
                let put = put
                    .tab
                    .map(wire::read_tab)
                    .ok_or_else(|| NotChanged::Malformed("the request names no tab".to_string()))?;
                self.change(|state| state.put_tab(put))
            }
            Ask::DropTabs(dropped) => {
                let tabs: Vec<_> = dropped.tabs.into_iter().map(tab).collect();
                self.change(|state| state.drop_tabs(&tabs))
            }
            Ask::SetFrame(set) => {
                let frame = set.frame.map(wire::read_frame);
                self.change(|state| {
                    state.set_frame(&window(set.window_id), frame, set.full_screen, set.display_id)
                })
            }
            Ask::SetPresentation(set) => {
                let presentation =
                    set.presentation.map(wire::read_presentation).ok_or_else(|| {
                        NotChanged::Malformed("the request names no presentation".to_string())
                    })?;
                self.change(|state| state.set_presentation(&window(set.window_id), presentation))
            }
            Ask::SetOpen(set) => {
                self.change(|state| state.set_open(&window(set.window_id), set.open))
            }
            Ask::PutFloat(put) => self.put_float(put),
            Ask::SetFloat(set) => self.set_float(set),
            Ask::DropFloat(dropped) => {
                let daemon = muster_core::composition::DaemonId::new(dropped.daemon);
                let pane = muster_core::mirror::backend::PaneId::new(dropped.pane_id);
                self.change(|state| state.drop_float(&daemon, &pane, dropped.rev))
            }
            Ask::SetFocusedFloat(focus) => {
                let pane = focus.pane_id.map(muster_core::mirror::backend::PaneId::new);
                self.change(|state| {
                    state.set_focused_float(&window(focus.window_id), pane.as_ref())
                })
            }
        }
    }

    fn put_float(
        &self,
        put: proto::workspace_request::PutFloat,
    ) -> Result<Option<WorkspaceState>, NotChanged> {
        let bounds = put
            .bounds
            .map(wire::read_bounds)
            .ok_or_else(|| NotChanged::Malformed("the float has no bounds".to_string()))?;
        let entry = WindowFloatingEntry {
            pane_id: muster_core::mirror::backend::PaneId::new(put.pane_id),
            daemon: muster_core::composition::DaemonId::new(put.daemon),
            bounds,
            minimized: put.minimized,
            z_order: 0,
            rev: 0,
        };
        let window = muster_core::composition::WindowName::new(put.window_id);
        self.change(|state| state.put_float(&window, entry, put.above_rev))
    }

    fn set_float(
        &self,
        set: proto::workspace_request::SetFloat,
    ) -> Result<Option<WorkspaceState>, NotChanged> {
        use muster_core::floating::StackPosition;
        use proto::workspace_request::set_float::Change;
        let malformed = |why: &str| NotChanged::Malformed(why.to_string());
        let change = match set.change {
            Some(Change::Bounds(bounds)) => FloatChange::Bounds(wire::read_bounds(bounds)),
            Some(Change::Minimized(minimized)) => FloatChange::Minimized(minimized),
            Some(Change::StackPosition(position)) => {
                match proto::StackPosition::try_from(position) {
                    Ok(proto::StackPosition::Front) => FloatChange::Stack(StackPosition::Front),
                    Ok(proto::StackPosition::Back) => FloatChange::Stack(StackPosition::Back),
                    _ => return Err(malformed("choose the front or back of the stack")),
                }
            }
            None => return Err(malformed("the request carries no floating change")),
        };
        let daemon = muster_core::composition::DaemonId::new(set.daemon);
        let pane = muster_core::mirror::backend::PaneId::new(set.pane_id);
        self.change(|state| state.set_float(&daemon, &pane, change))
    }

    /// Whether there is anything to keep: a state something changed, or a file from before. A
    /// daemon that keeps no workspace has neither, and so leaves no file and sends nothing.
    fn kept(&self, state: &WorkspaceState) -> bool {
        *state != WorkspaceState::default() || self.path.exists()
    }

    /// Stops changes for a handoff and gives the state to send, or nothing when there is none
    /// this daemon could read or none to keep. The file is written too, for a daemon too old to
    /// be sent it.
    pub(crate) fn freeze(&self) -> Option<proto::WorkspaceSnapshot> {
        let sent = {
            let held = self.held();
            self.frozen.store(true, Ordering::SeqCst);
            (held.off.is_none() && self.kept(&held.state)).then(|| snapshot(&held.state))
        };
        self.save();
        sent
    }

    /// Takes changes again, after a handoff that failed.
    pub(crate) fn thaw(&self) {
        self.frozen.store(false, Ordering::SeqCst);
    }

    /// Writes the state as it is now, unless the file already holds it. False when the file
    /// could not be written; the state stays in memory and the next save tries again.
    pub(crate) fn save(&self) -> bool {
        let mut written = poison::lock(&self.written, "daemon.workspace.written");
        let state = {
            let held = self.held();
            if held.off.is_some() {
                return true;
            }
            held.state.clone()
        };
        if !self.kept(&state) {
            return true;
        }
        let saved = store::encode(&state).and_then(|bytes| {
            if written.as_ref() != Some(&bytes) {
                store::save(&self.path, &bytes)?;
                *written = Some(bytes);
            }
            Ok(())
        });
        match saved {
            Ok(()) => true,
            Err(error) => {
                log::warn(
                    "workspace.not_saved",
                    fields! {
                        "path" => self.path.display(),
                        "error" => error,
                        "workspace_rev" => state.workspace_rev(),
                        "impact" => "the windows are as they should be while this daemon runs, \
                                     and a restart would bring back an older arrangement; the \
                                     next change writes again, and so does a handoff or a stop",
                        "check" => "the disk the file is on and the directory's permissions",
                    },
                );
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use muster_core::composition::WindowName;

    use super::state::WindowRecord;
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("muster-workspace-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        dir.join("daemon.sock")
    }

    fn started(socket: &Path) -> Workspace {
        let workspace = Workspace::new(socket);
        workspace.start();
        workspace
    }

    fn open(workspace: &Workspace, name: &str) -> WorkspaceState {
        let record = WindowRecord::new(WindowName::new(name));
        workspace
            .change(|state| state.put_window(record))
            .expect("the change is made")
            .expect("it altered something")
    }

    #[test]
    fn a_daemon_started_again_holds_what_the_last_one_saved() {
        let socket = scratch("restart");
        let first = started(&socket);
        let state = open(&first, "window-1");
        assert!(first.save());

        let second = started(&socket);

        assert_eq!(second.now(), Ok(state));
    }

    #[test]
    fn a_change_that_alters_nothing_gives_no_state_to_tell_of() {
        let workspace = started(&scratch("no-change"));
        open(&workspace, "window-1");

        let again = workspace
            .change(|state| state.put_window(WindowRecord::new(WindowName::new("window-1"))));

        assert_eq!(again, Ok(None));
    }

    #[test]
    fn a_refused_change_says_why() {
        let workspace = started(&scratch("refused"));
        let nowhere = WindowName::new("window-9");

        let refused = workspace.change(|state| state.remove_window(&nowhere));

        assert_eq!(refused, Err(NotChanged::Refused(Refused::NoSuchWindow(nowhere))));
    }

    #[test]
    fn a_damaged_file_is_moved_aside_and_the_workspace_starts_empty() {
        let socket = scratch("corrupt");
        let path = store::path_for(&socket);
        std::fs::write(&path, b"{ not json").expect("write");

        let workspace = started(&socket);

        assert_eq!(workspace.now(), Ok(WorkspaceState::default()));
        assert!(!path.exists());
        let aside: Vec<String> = std::fs::read_dir(path.parent().expect("a directory"))
            .expect("read the directory")
            .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("daemon.workspace.json.corrupt-"))
            .collect();
        assert_eq!(aside.len(), 1, "{aside:?}");

        open(&workspace, "window-1");
        assert!(workspace.save());
        assert!(path.exists());
    }

    #[test]
    fn a_newer_daemons_file_is_left_alone_and_every_change_refused() {
        let socket = scratch("newer");
        let path = store::path_for(&socket);
        let newer = br#"{"schema_version": 2, "shape": "unknown"}"#;
        std::fs::write(&path, newer).expect("write");

        let workspace = started(&socket);

        let refused = workspace
            .change(|state| state.put_window(WindowRecord::new(WindowName::new("window-1"))));
        assert!(matches!(refused, Err(NotChanged::Off(why)) if why.contains("newer Muster")));
        assert!(workspace.now().is_err());
        assert!(workspace.save());
        assert_eq!(std::fs::read(&path).expect("read"), newer);
    }

    #[test]
    fn a_workspace_nothing_changed_sends_nothing_and_leaves_no_file() {
        let socket = scratch("untouched");
        let workspace = started(&socket);

        assert_eq!(workspace.freeze(), None);
        assert!(workspace.save());

        assert!(!store::path_for(&socket).exists());
    }

    #[test]
    fn a_frozen_workspace_refuses_changes_until_it_thaws() {
        let workspace = started(&scratch("frozen"));
        let state = open(&workspace, "window-1");

        let sent = workspace.freeze().expect("a state to send");

        assert_eq!(wire::state(sent), Ok(state));
        let refused = workspace
            .change(|state| state.put_window(WindowRecord::new(WindowName::new("window-2"))));
        assert_eq!(refused, Err(NotChanged::HandingOver));

        workspace.thaw();
        open(&workspace, "window-2");
    }

    #[test]
    fn a_daemon_taking_over_holds_what_it_was_sent_and_not_what_the_file_says() {
        let socket = scratch("adopt");
        let first = started(&socket);
        open(&first, "window-1");
        assert!(first.save());
        // What the file never got: the last daemon could not write it.
        let state = open(&first, "window-2");
        let sent = snapshot(&state);

        let second = Workspace::new(&socket);
        second.adopt(sent).expect("adopted");
        second.start();

        assert_eq!(second.now(), Ok(state.clone()));
        assert_eq!(started(&socket).now(), Ok(state));
    }

    #[test]
    fn a_state_that_breaks_a_rule_is_not_adopted() {
        let first = started(&scratch("adopt-refused"));
        let mut sent = snapshot(&open(&first, "window-1"));
        sent.focused_window = Some("window-9".to_string());

        let refused = Workspace::new(&scratch("adopt-refusing")).adopt(sent);

        assert!(refused.as_ref().is_err_and(|why| why.contains("window-9")), "{refused:?}");
    }

    #[test]
    fn a_save_that_fails_keeps_the_state_and_the_next_one_writes_it() {
        let socket = scratch("unwritable");
        let workspace = started(&socket);
        let directory = socket.parent().expect("a directory").to_path_buf();
        let state = open(&workspace, "window-1");
        std::fs::remove_dir_all(&directory).expect("remove the directory");

        assert!(!workspace.save());
        assert_eq!(workspace.now(), Ok(state.clone()));

        std::fs::create_dir_all(&directory).expect("put the directory back");
        assert!(workspace.save());
        assert_eq!(started(&socket).now(), Ok(state));
    }
}
