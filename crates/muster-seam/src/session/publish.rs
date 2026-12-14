//! Building views, rosters, and arrangements, publishing them to the shell, saving and
//! restoring window arrangements, and managing presentation chrome settings.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use muster_core::attention::{Attend, GroupKey};
use muster_core::composition::{
    Composition, DaemonId, Frame, HeldWindow, PaneKey, Presentation, Saved, View, ViewPane,
    WindowName, saved,
};
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::mirror::Mirror;
use muster_core::mirror::backend::{PaneId, TabId};
use muster_core::roster::{Numbering, Roster};
use muster_core::spanning;

use crate::proto::{Event, PresentationChanged, RosterChanged, ViewChanged, event};
use crate::watch::{self, Seen};
use crate::{convert, ffi, watchdog};

use super::{
    PUBLISHING, SESSION, Session, Window, WindowId, announce_asking, announce_attention,
    announce_state, banners, conversation, machine_colors, move_departed_parts,
    read_what_is_looked_at, tell_focus, workspace_sync,
};

/// Shows or puts away the roster, without asking what it was.
///
/// The half of [`toggle_sidebar`] that is not the toggle. Split out so a problem can open the
/// roster without a second copy of "write it, tell the shell, save it" - which is exactly the
/// kind of second copy that ends up forgetting the save.
pub(super) fn set_sidebar(window: WindowId, shown: bool) {
    let (name, presentation) = {
        let mut session = poison::lock(&SESSION, "session");
        let showing = &mut session.windows[window];
        if showing.presentation.sidebar == shown {
            return;
        }
        showing.presentation.sidebar = shown;
        (showing.name.clone(), showing.presentation.clone())
    };
    announce_presentation(&name, &presentation);
    publish("sidebar");
}

/// Makes the roster this wide, as far as its limits allow, and says what it settled on.
///
/// Saved rather than published, like the window's frame: a drag sends one of these per step and
/// nothing the window shows of a session has moved. The shell draws the width it is answered
/// with, so a drag past a limit settles at the limit.
pub(crate) fn set_sidebar_width(window: WindowId, width: f64) {
    let (name, presentation) = {
        let mut session = poison::lock(&SESSION, "session");
        let sized = &mut session.windows[window];
        sized.presentation = sized.presentation.clone().with_sidebar_width(width);
        let answer = (sized.name.clone(), sized.presentation.clone());
        save(&mut session, window);
        answer
    };
    announce_presentation(&name, &presentation);
}

/// Folds the roster's Hidden caption, or opens it, and says so.
///
/// Saved rather than published, as a width is: nothing the window shows of a session has moved,
/// only how much of its list is drawn.
pub(crate) fn set_hidden_collapsed(window: WindowId, collapsed: bool) {
    let (name, presentation) = {
        let mut session = poison::lock(&SESSION, "session");
        let folded = &mut session.windows[window];
        folded.presentation.hidden_collapsed = collapsed;
        let answer = (folded.name.clone(), folded.presentation.clone());
        save(&mut session, window);
        answer
    };
    log::info("presentation.hidden", fields! { "collapsed" => collapsed });
    announce_presentation(&name, &presentation);
}

pub(crate) fn set_needs_you_folded(window: WindowId, folded: bool) {
    let (name, presentation) = {
        let mut session = poison::lock(&SESSION, "session");
        let held = &mut session.windows[window];
        held.presentation.needs_you_folded = folded;
        let answer = (held.name.clone(), held.presentation.clone());
        save(&mut session, window);
        answer
    };
    announce_presentation(&name, &presentation);
}

pub(crate) fn set_helpers_open(window: WindowId, parent: PaneKey, open: bool) {
    {
        let mut session = poison::lock(&SESSION, "session");
        let held = &mut session.windows[window];
        if open {
            held.helpers_open.insert(parent);
        } else {
            held.helpers_open.remove(&parent);
        }
    }
    publish("helpers_open");
}

pub(crate) fn set_tab_folded(window: WindowId, tab: &TabId, folded: bool) {
    {
        let mut session = poison::lock(&SESSION, "session");
        let held = &mut session.windows[window];
        if !held.composition.tabs().any(|held| &held.id == tab) {
            return;
        }
        if folded {
            held.presentation.folded_tabs.insert(tab.clone());
        } else {
            held.presentation.folded_tabs.remove(tab);
        }
    }
    publish("tab_folded");
}

impl Session {
    /// What this window is showing, right now.
    ///
    /// Every daemon's mirror is locked for the length of it, in the map's own order. That
    /// order is what makes it safe: the only other path taking two of these locks takes them
    /// one at a time and lets go of the mirror before it asks for the session.
    pub(super) fn view(&self, window: WindowId) -> View {
        let mirrors = self.mirrors();
        self.view_with(window, &mirrors)
    }

    /// [`Session::view`] from mirrors the caller already holds, so a publish over every window
    /// locks each mirror once rather than once per window.
    pub(super) fn view_with(
        &self,
        window: WindowId,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> View {
        let attaching = self.attaching();
        let view = View::of(
            &self.windows[window].composition,
            |daemon| mirrors.get(daemon).map(|held| &**held),
            |daemon| attaching.contains(daemon),
            |daemon| self.daemon_socket(daemon),
            |daemon| self.remote(daemon),
            |daemon, pane| self.view_pane(window, daemon, pane, mirrors),
        );
        if self.windows[window].floating.is_empty() {
            return view;
        }
        let floats = self.window_floats_drawn(window, mirrors);
        view.floating_over_window(
            &floats,
            self.windows[window].float_with_keyboard(),
            |daemon| muster_core::composition::ViewMachine {
                daemon: daemon.clone(),
                socket: self.daemon_socket(daemon),
                remote: self.remote(daemon),
            },
            |daemon, pane| self.view_pane(window, daemon, pane, mirrors),
        )
    }

    /// How every tab this window holds is arranged, in tab order, shown or not
    /// ([`View::arranged`]).
    pub(super) fn arranged(&self, window: WindowId) -> Vec<View> {
        let mirrors = self.mirrors();
        let attaching = self.attaching();
        let composition = &self.windows[window].composition;
        composition
            .tabs()
            .filter_map(|tab| self.arranged_with(window, &tab.id, &mirrors, &attaching))
            .collect()
    }

    pub(super) fn arranged_with(
        &self,
        window: WindowId,
        tab: &TabId,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
        attaching: &BTreeSet<DaemonId>,
    ) -> Option<View> {
        View::arranged(
            &self.windows[window].composition,
            tab,
            |daemon| mirrors.get(daemon).map(|held| &**held),
            |daemon| attaching.contains(daemon),
            |daemon| self.daemon_socket(daemon),
            |daemon| self.remote(daemon),
            |daemon, pane| self.view_pane(window, daemon, pane, mirrors),
        )
    }

    fn view_pane(
        &self,
        window: WindowId,
        daemon: &DaemonId,
        pane: &PaneId,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> ViewPane {
        let key = PaneKey::new(daemon, pane);
        let zoom_selected = self.windows[window].composition.zoom_selection.contains(pane);
        let selected = |mut view: ViewPane| {
            view.zoom_selected = zoom_selected;
            view
        };
        let offset = self.font_sizes.offset(&key);
        let record = mirrors.get(daemon).and_then(|mirror| mirror.pane(pane));
        if let Some(record) = record {
            if let Some(target) = record.kind.conversation() {
                let group = conversation::route_for_pane(
                    mirrors,
                    target,
                    &key,
                    &self.windows[window].conversations,
                );
                return selected(ViewPane::for_conversation(
                    pane.clone(),
                    conversation_group(group, target),
                ));
            }
            if let Some(canvas) = record.kind.canvas() {
                return selected(ViewPane::for_canvas(pane.clone(), canvas.info.clone(), offset));
            }
        }
        ViewPane {
            id: pane.clone(),
            zoom_selected,
            canvas: None,
            conversation: None,
            link_socket_path: self
                .channel(daemon, pane)
                .filter(|_| record.is_none_or(muster_core::mirror::backend::Pane::has_terminal))
                .map(|held| held.link_path().to_string()),
            font_size_offset: offset,
            bridge_restarts: self.bridge_restarts(window, &key),
        }
    }

    /// Everything the attached daemons hold, and which of it is on screen.
    ///
    /// Takes the view rather than recomputing what is visible, so the two answers cannot
    /// disagree - a row marked hidden while its surface is on screen is the sidebar being
    /// wrong about the window beside it.
    ///
    /// Locks every mirror for the length of it, in the map's own order, on the same terms as
    /// [`Session::view`].
    pub(super) fn roster(&self, window: WindowId, view: &View) -> Roster {
        let mirrors = self.mirrors();
        self.roster_with(window, view, &mirrors)
    }

    /// [`Session::roster`] from mirrors the caller already holds, as [`Session::view_with`].
    pub(super) fn roster_with(
        &self,
        window: WindowId,
        view: &View,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> Roster {
        let mut roster = Roster::of(
            &self.windows[window].composition,
            |daemon| mirrors.get(daemon).map(|held| &**held),
            view.showing(),
        );
        let held = &self.windows[window];
        for tab in &mut roster.tabs {
            tab.folded = held.presentation.folded_tabs.contains(&tab.id);
            if view.tab.as_ref() == Some(&tab.id) {
                tab.zoomed_pane_ids.clone_from(&view.zoomed_panes);
                tab.tab_tile_count = view.tab_tile_count;
            }
        }
        for pane in roster.tabs.iter_mut().chain(&mut roster.hidden).flat_map(|tab| &mut tab.panes)
        {
            pane.helpers_open = held.helpers_open.contains(&pane.key);
        }
        if self.quick_terminal.settings.show_in_agent_list
            && let Some((daemon, pane)) =
                self.quick_terminal_record(|id| mirrors.get(id).map(|held| &**held))
        {
            let visible = self.quick_terminal.showing().is_some();
            roster.quick_terminal =
                Some(muster_core::roster::RosterPane::quick_terminal(&daemon, pane, visible));
        }
        let floats = self.window_floats_drawn(window, mirrors);
        for (stack_index, float) in floats.iter().enumerate() {
            let daemon = &float.pane.daemon;
            let Some(pane) = mirrors.get(daemon).and_then(|held| held.pane(&float.pane.pane))
            else {
                continue;
            };
            let placement = muster_core::floating::Placement {
                bounds: float.bounds,
                minimized: float.minimized,
                stack_index,
            };
            let mut row = muster_core::roster::RosterPane::window_float(daemon, pane, placement);
            row.helpers_open = held.helpers_open.contains(&row.key);
            roster.window_floating.push(row);
        }
        roster
    }

    /// Every other window the record knows, with a roster of the tabs each holds.
    pub(super) fn other_windows(
        &self,
        me: WindowId,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> Vec<(HeldWindow, Roster)> {
        let me = &self.windows[me];
        let holders = self.holding.holders();
        holders
            .windows()
            .filter(|window| window.name != me.name)
            .map(|window| {
                let theirs = self.held_composition(window, me, mirrors);
                let roster = Roster::of(
                    &theirs,
                    |daemon| mirrors.get(daemon).map(|held| &**held),
                    &BTreeSet::new(),
                );
                (window.clone(), roster)
            })
            .collect()
    }

    /// Another window's tabs, in a composition of their own laid out as its record says.
    ///
    /// Built as that window would build them on reopening, so a tab is described and drawn the
    /// same way here as in the window that has it: the same labels and pane order, and each
    /// machine's part in the order and at the width its file gives. A file that does not read
    /// leaves the parts as a reconcile opens them, which is equal widths.
    fn held_composition(
        &self,
        window: &HeldWindow,
        me: &Window,
        mirrors: &BTreeMap<&DaemonId, MutexGuard<'_, Mirror>>,
    ) -> Composition {
        let mut theirs = Composition::new();
        for daemon in me.composition.daemons() {
            theirs.attach_daemon(daemon.clone());
        }
        for tab in self.holding.holders().held_by(&window.name) {
            theirs.hold(tab.clone());
        }
        for (daemon, mirror) in mirrors {
            theirs.reconcile(daemon, mirror);
        }
        if let Some(saved) = (!window.arrangement.is_empty())
            .then(|| another_windows_arrangement(&window.arrangement))
            .flatten()
        {
            theirs.lay_out_like(&saved);
        }
        theirs
    }

    /// How every tab a closed window holds is arranged ([`Session::held_composition`]).
    ///
    /// No pane in it has a bridge or a font size of its own here, because nothing draws it.
    pub(super) fn arranged_closed(&self, window: &HeldWindow, me: WindowId) -> Vec<View> {
        let mirrors = self.mirrors();
        let composition = self.held_composition(window, &self.windows[me], &mirrors);
        let attaching = self.attaching();
        composition
            .tabs()
            .filter_map(|tab| {
                View::arranged(
                    &composition,
                    &tab.id,
                    |daemon| mirrors.get(daemon).map(|held| &**held),
                    |daemon| attaching.contains(daemon),
                    |daemon| self.daemon_socket(daemon),
                    |daemon| self.remote(daemon),
                    |daemon, pane| {
                        if let Some(record) = mirrors.get(daemon).and_then(|m| m.pane(pane)) {
                            if let Some(target) = record.kind.conversation() {
                                return ViewPane::for_conversation(
                                    pane.clone(),
                                    conversation_group(
                                        conversation::route(&mirrors, target),
                                        target,
                                    ),
                                );
                            }
                            if let Some(canvas) = record.kind.canvas() {
                                return ViewPane::for_canvas(pane.clone(), canvas.info.clone(), 0);
                            }
                        }
                        ViewPane {
                            id: pane.clone(),
                            zoom_selected: false,
                            canvas: None,
                            conversation: None,
                            link_socket_path: None,
                            font_size_offset: 0,
                            bridge_restarts: 0,
                        }
                    },
                )
            })
            .collect()
    }

    /// What ⌘1 to ⌘9 name at this moment.
    ///
    /// The armed tab is this session's and the rest is [`Numbering::of`]'s, so that the corpus
    /// is exercising the same function the window runs on rather than a second copy of the same
    /// reasoning.
    pub(super) fn numbering(&self, window: WindowId, roster: &Roster) -> Numbering {
        Numbering::of(self.windows[window].armed.as_ref(), roster)
    }
}

fn conversation_group(
    group: Option<GroupKey>,
    target: &muster_core::attention::ConversationTarget,
) -> GroupKey {
    group.unwrap_or_else(|| GroupKey { daemon: DaemonId::new(""), group: target.group.clone() })
}

/// [`announce_roster`] for every open window, after something changed what every roster says.
pub(crate) fn announce_rosters() {
    let windows = poison::lock(&SESSION, "session").windows.opened();
    for window in windows {
        announce_roster(window);
    }
}

/// Says what exists and what reaches it, without settling anything else.
///
/// The narrow half of [`publish`], for the callers that have changed which rows carry numbers
/// and nothing else. Going through `publish` would reconcile every daemon and save the
/// composition on a keystroke, which is a lot of work to say that a number moved.
pub(crate) fn announce_roster(window: WindowId) {
    let _publishing = poison::lock(&PUBLISHING, "publishing");
    let (roster, numbering, message) = {
        let mut session = poison::lock(&SESSION, "session");
        let roster = session.roster(window, &session.view(window));
        let numbering = session.numbering(window, &roster);
        let message = convert::roster(&roster, &numbering, &machine_colors());
        let announced = &mut session.windows[window];
        let unseen = announced.sent.roster(&message);
        (roster, numbering, unseen.then(|| (announced.name.clone(), message)))
    };
    let Some((name, message)) = message else { return };
    // The same line `publish` writes, because the question a run log has to answer about this
    // is "which rows carried numbers, and when" - and half the answers arriving on a line that
    // says nothing would make the log worse than no log for exactly the feature it is for.
    log::info(
        "roster.numbering",
        fields! {
            "numbering" => describe_numbering(&numbering),
            "window" => name.to_string(),
            "tabs" => roster.tabs().count().to_string(),
            "panes" => roster.panes().count().to_string(),
        },
    );
    ffi::emit(&Event::new(event::Payload::RosterChanged(message)).for_window(name.as_str()));
}

/// One numbering, as a log line says it.
fn describe_numbering(numbering: &Numbering) -> String {
    match numbering {
        Numbering::Panes => "panes".to_string(),
        Numbering::Tabs => "tabs".to_string(),
        Numbering::PanesIn(key) => format!("panes in {key}"),
    }
}

/// Writes the arrangement down, if it has changed since the last time.
///
/// Called from `publish`, which is every moment composition is settled - and most of those
/// change nothing about it, because a publish also follows every agent transition. So the
/// comparison is against the text last written rather than against the record: the same
/// arrangement renders to the same bytes, and identical bytes are a write that does not
/// happen.
///
/// Replaced rather than appended to, through a temporary beside it: a window that quit while
/// this was half-written would otherwise come back to a file that parses as far as the third
/// region and stops.
pub(super) fn save(session: &mut Session, window: WindowId) {
    if !session.windows[window].is_open() {
        return;
    }
    let arrangement = arrangement_of(session, window);
    // Only its chrome: this is called between publishes, when a tab may have moved to a
    // window whose own account has not been taken yet.
    workspace_sync::note_chrome(session, window, &arrangement.presentation);
    write(&mut session.windows[window], &arrangement);
    workspace_sync::follow(session);
}

/// Writes every open window's arrangement down, and has the workstation's daemon told what
/// changed. For a moment at which every window's composition is settled, since a tab that
/// moved between two windows is one change to the daemon and not two.
pub(super) fn save_all(session: &mut Session) {
    for window in session.windows.opened() {
        let arrangement = arrangement_of(session, window);
        workspace_sync::note(session, window, &arrangement);
        write(&mut session.windows[window], &arrangement);
    }
    workspace_sync::follow(session);
}

/// A window's arrangement as it stands: what its file holds, and what the workstation's daemon
/// is told of it.
pub(super) fn arrangement_of(session: &Session, window: WindowId) -> Saved {
    // A tab its daemons keep as one tree has its widths in that tree (MIP-8, section 9).
    let kept: BTreeSet<TabId> = {
        let mirrors = session.mirrors();
        let mirror = |machine: &DaemonId| mirrors.get(machine).map(|held| &**held);
        session.windows[window]
            .composition
            .tabs()
            .filter(|tab| spanning::tree_kept(tab, mirror))
            .map(|tab| tab.id.clone())
            .collect()
    };
    let window = &session.windows[window];
    let mut arrangement =
        Saved::of(&window.composition, window.presentation.clone(), &session.font_sizes)
            .forgetting_weights(|tab| kept.contains(tab));
    if let Some(left) = &window.left {
        arrangement = arrangement.keeping(left, &window.awaiting);
    }
    arrangement.removed = window.removed.iter().cloned().collect();
    arrangement.departed_parts = window.departed_parts.iter().cloned().collect();
    for daemon in window.departed.values() {
        if arrangement.daemons.iter().all(|kept| kept.id != daemon.id) {
            arrangement.daemons.push(daemon.clone());
        }
    }
    arrangement
}

fn write(window: &mut Window, arrangement: &Saved) {
    let Some((path, written)) = window.arrangement.as_mut() else { return };
    let text = saved::to_toml(arrangement);
    if &text == written {
        return;
    }

    let file = PathBuf::from(&*path);
    let staged = file.with_extension("writing");
    let result = std::fs::create_dir_all(file.parent().unwrap_or(Path::new(".")))
        .and_then(|()| std::fs::write(&staged, &text))
        .and_then(|()| std::fs::rename(&staged, &file));

    match result {
        Ok(()) => *written = text,
        Err(error) => {
            log::warn(
                "composition.save.failed",
                fields! {
                    "path" => path.clone(),
                    "detail" => error.to_string(),
                    "impact" => "this window opens as a first launch does next time - the \
                                 daemons and their panes are unaffected, only the arrangement",
                    "check" => "whether that directory exists and is writable",
                },
            );
            // Cleared so a directory that becomes writable again is picked up by the next
            // publish rather than after the arrangement happens to change twice.
            written.clear();
        }
    }
}

/// The arrangement this window was left in, or nothing.
///
/// A file that will not read is a log line and nothing more. Every way this fails ends with a
/// window that opens the way a first launch does, which is a worse morning and not a broken
/// one - and refusing to open at all over a state file would be the wrong trade by a mile.
pub(super) fn saved_arrangement(window: WindowId) -> Option<Saved> {
    let path = arrangement_path(&poison::lock(&SESSION, "session").windows[window])?;
    saved_arrangement_at(&path)
}

/// Where a window's arrangement is written, if it remembers one.
pub(super) fn arrangement_path(window: &Window) -> Option<String> {
    window.arrangement.as_ref().map(|(path, _)| path.clone())
}

/// The arrangement at `path`, or nothing, on the terms [`saved_arrangement`] gives.
pub(super) fn saved_arrangement_at(path: &str) -> Option<Saved> {
    let text = std::fs::read_to_string(path).ok()?;
    match saved::from_toml(&text) {
        Ok(saved) => Some(saved),
        Err(detail) => {
            log::warn(
                "composition.restore.failed",
                fields! {
                    "path" => path,
                    "detail" => detail,
                    "impact" => "this window opens as a first launch does; nothing about the \
                                 daemons or their panes is affected",
                    "check" => "the file itself - it is TOML, and it is replaced by the next \
                                arrangement this window settles on",
                },
            );
            None
        }
    }
}

/// Writes the arrangement of a window no process here has shown, unless it already has one, and
/// says whether it has one now. Until it is written the window cannot be opened: the shell
/// opens a window by name onto the file of that name.
pub(super) fn start_arrangement(file: &Path, arrangement: &Saved) -> bool {
    if file.exists() {
        return true;
    }
    let staged = file.with_extension("writing");
    let result = std::fs::create_dir_all(file.parent().unwrap_or(Path::new(".")))
        .and_then(|()| std::fs::write(&staged, saved::to_toml(arrangement)))
        .and_then(|()| std::fs::rename(&staged, file));
    if let Err(error) = &result {
        log::warn(
            "composition.start.failed",
            fields! {
                "path" => file.display(),
                "error" => error,
                "impact" => "a window the workstation's daemon holds has no arrangement here, so \
                             it cannot be opened and is dropped from the record of windows",
                "check" => "whether the directory can be written, and the disk has room",
            },
        );
    }
    result.is_ok()
}

/// Another window's arrangement, for laying out its tabs in an answer about it.
///
/// Read on every `muster window` and every redraw of a layout watch, so a file that will not read
/// is said once per file rather than each time, and in the words of a read: no window opens from
/// it here.
pub(super) fn another_windows_arrangement(path: &str) -> Option<Saved> {
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let text = std::fs::read_to_string(path).ok()?;
    match saved::from_toml(&text) {
        Ok(saved) => Some(saved),
        Err(detail) => {
            if poison::lock(&SAID, "unreadable-arrangements").insert(path.to_string()) {
                log::warn(
                    "composition.read.failed",
                    fields! {
                        "path" => path,
                        "detail" => detail,
                        "impact" => "this window's tabs are described without their layout; \
                                     when it opens, it opens as a first launch does",
                        "check" => "the file itself - it is TOML, and it is replaced by the next \
                                    arrangement that window settles on",
                    },
                );
            }
            None
        }
    }
}

/// The window's own chrome as the file left it, or what a first launch gets.
///
/// Read from disk rather than from the session, because the one caller outside the restore asks
/// during launch: a shell has to know where to put the window before it shows it, and `open()`
/// has not run yet. One function so the two answers cannot differ.
pub(crate) fn saved_presentation(window: WindowId) -> Presentation {
    saved_arrangement(window).map(|saved| saved.presentation).unwrap_or_default()
}

/// Says where the window has settled, so the next launch can put it back.
///
/// One way only. Nothing here announces a `PresentationChanged` in reply, because the shell is
/// the only thing that can move a window and telling it a frame would mean answering a drag
/// that is still happening with where it started.
///
/// Saved rather than published, which is where this differs from every other change here. A
/// frame moves nothing the window is showing, and a drag produces a hundred of these a second -
/// so republishing a view and a roster for each would be per-event work in the one path that
/// cannot afford it. The file is the only thing that has to hear about it.
///
/// A report that arrives before the window has opened is remembered and not written, which is
/// the ordinary case at launch: the shell has a frame the moment the window exists, and the
/// arrangement it would be saved over has not been read yet. `open` writes it a moment later.
///
/// `frame` is in the platform's coordinates and goes to the arrangement file. `top_left` is the
/// same rectangle measured from the primary display's top left, with the display it is on, and
/// goes to the workstation's daemon.
///
/// `by_system` is a move nobody made: the shell applying a frame it was sent, or the platform
/// rearranging windows around a display. The file takes it and the daemon is not told the
/// frame, so the one recorded there is still where the window goes back to. Whether the window
/// is full-screen is a fact either way, and is taken.
pub(crate) fn set_window_frame(
    window: WindowId,
    frame: Option<Frame>,
    full_screen: bool,
    top_left: Option<Frame>,
    display_id: Option<String>,
    by_system: bool,
) {
    let mut session = poison::lock(&SESSION, "session");
    let moved = &mut session.windows[window];
    moved.presentation = moved.presentation.clone().with_frame(frame, full_screen);
    if by_system {
        moved.placed.sits_at(top_left, display_id);
    } else {
        moved.placed = workspace_sync::Placed::reported(top_left, display_id);
    }
    save(&mut session, window);
}

fn settle_folds(session: &mut Session) {
    let holding = &session.holding;
    for window in session.windows.values_mut() {
        if window.is_open() {
            let tabs: BTreeSet<_> = window.composition.tabs().map(|tab| tab.id.clone()).collect();
            let pending: BTreeSet<_> = window
                .left
                .iter()
                .flat_map(|left| &left.tabs)
                .filter(|tab| {
                    holding.holds(&window.name, &tab.id)
                        && tab.regions.iter().any(|region| window.awaiting.contains(&region.daemon))
                })
                .map(|tab| tab.id.clone())
                .collect();
            window
                .presentation
                .folded_tabs
                .retain(|tab| tabs.contains(tab) || pending.contains(tab));
        }
    }
    for window in session.windows.opened() {
        if let Some(pane) = session.keyboard_key(window) {
            let held = &mut session.windows[window];
            if held.last_keyboard.as_ref().is_some_and(|last| last != &pane)
                && let Some(tab) = held.composition.showing()
            {
                held.presentation.folded_tabs.remove(tab);
            }
            held.last_keyboard = Some(pane);
        }
    }
}

/// Terminal titles can change with every frame of an agent's spinner.
pub(super) fn publish_title_change(cause: &'static str) {
    static PENDING: AtomicBool = AtomicBool::new(false);
    const INTERVAL: Duration = Duration::from_millis(250);
    if !PENDING.swap(true, Ordering::AcqRel) {
        std::thread::spawn(move || {
            std::thread::sleep(INTERVAL);
            // Re-arm before reading the mirror so a title arriving during the publish is sent.
            PENDING.store(false, Ordering::Release);
            publish(cause);
        });
    }
}

fn settle_windows(session: &mut Session) {
    // Before the view is built, and over every daemon rather than whichever one prompted
    // this. Several paths change what is on screen without going near a reconcile:
    // showing a tab that was just created, surfacing a pane from the sidebar, giving a
    // daemon its first region, reopening a saved arrangement. Making this a precondition
    // of building the view means none of them can get it wrong, rather than each having
    // to remember - and both halves have already been got wrong that way.
    //
    // A region that has not been reconciled has no pane, so nothing in it has the
    // keyboard and every keybinding meaning "the focused pane" is refused. A pane with no
    // channel is one a shell must not spawn a bridge for, so it renders blank until
    // something republishes.
    let daemons: Vec<DaemonId> = session.backends.keys().cloned().collect();
    for daemon in &daemons {
        session.reconcile(daemon);
    }
    settle_folds(session);
    session.rebase_bridge_counts();
    for window in session.windows.ids() {
        super::zoom::prune_selection(session, window);
    }
}

/// Tells the shell what each window is showing.
///
/// The whole view rather than what moved. A shell handed the whole answer holds no picture
/// of its own to patch, and the message is a few hundred bytes for a window nobody can fill
/// past about fifteen panes.
/// `cause` names what asked, for the log line that says a window moved.
///
/// Every window at once, because what changed may be in any of them: a daemon's events say
/// nothing about which window shows the pane they are about. Windows divide the tabs between
/// them, so building every window's roster walks the same panes one window holding every tab
/// would; what each further window adds is its arrangement compared and its two messages
/// compared against the last ones it was sent.
pub(super) fn publish(cause: &str) {
    let publishing = poison::lock(&PUBLISHING, "publishing");
    // What the front window is showing is also the answer to which agents have been seen, so
    // the two are settled together rather than left to drift. `noticed` is the panes that were
    // waiting to be noticed and have now been - re-announced below, after the shell has been
    // handed the arrangement they appear in.
    let (published, noticed, focus, conversation_placements, zoom_writes, quick_terminal) = {
        let mut guard = poison::lock(&SESSION, "session");
        let session = &mut *guard;
        settle_windows(session);
        let quick_terminal = session.quick_terminal_changed();
        // Only the windows that have opened: one not yet open has no shell window to draw in,
        // and a view sent there would be lost while `sent` recorded it as delivered.
        let (mut built, conversation_placements) = {
            let mirrors = session.mirrors();
            session
                .windows
                .ids()
                .into_iter()
                .filter(|window| session.windows[*window].is_open())
                .map(|window| {
                    let view = session.view_with(window, &mirrors);
                    let roster = session.roster_with(window, &view, &mirrors);
                    let numbering = session.numbering(window, &roster);
                    let placed = conversation::placed_in(
                        &roster,
                        &mirrors,
                        &session.windows[window].conversations,
                    );
                    ((window, view, roster, numbering), (window, placed))
                })
                .unzip::<_, _, Vec<_>, Vec<_>>()
        };
        let zoom_writes = built
            .iter_mut()
            .filter_map(|(window, view, ..)| {
                session.open_channels(view);
                super::zoom::focus_changed(session, *window, view)
            })
            .collect();
        // Seen means on screen in the window in front, and only one window is in front. Fed
        // once, from that window: fed by each in turn, whichever published last would decide
        // what had been seen.
        let front = session.front;
        let in_front = built
            .iter()
            .find(|(window, ..)| *window == front)
            .map(|(_, view, ..)| view.showing().clone())
            .unwrap_or_default();
        let noticed = session.attention.showing(in_front);
        session.report_seen(&noticed.reported);
        // Here rather than in `focus`, because a split, a new tab, a tab step and a closed pane
        // all move the keyboard without going through it - and every one of them ends here.
        for (window, ..) in &built {
            if let Some(pane) = session.keyboard_key(*window) {
                session.windows[*window].focus_history.visited(pane);
            }
        }
        let keyboard = session.keyboard_key(front);
        let told = session.pane_focus.keyboard(keyboard);
        let focus = session.focus_reports(told);
        // The typeable watch is settled against what any window shows, and for a reason of its
        // own: what it says is that a pane renders and swallows what is typed into it, and a pane
        // no region is drawing renders nothing - so a socket bound for one is owed no bridge until
        // a window shows it. A window behind another is still drawing its panes.
        let mut shown: BTreeSet<PaneKey> =
            built.iter().flat_map(|(_, view, ..)| view.showing().iter().cloned()).collect();
        shown.extend(session.quick_terminal.showing().cloned());
        watchdog::showing(shown);
        // Here because this is the moment composition is settled, and because everything that
        // changes it ends up here - so nothing has to remember to save.
        save_all(session);
        session.forget_what_closed();
        let colors = machine_colors();
        let published: Vec<Published> = built
            .into_iter()
            .map(|(window, view, roster, numbering)| {
                let sent = &mut session.windows[window].sent;
                let view_message = convert::view(&view);
                let roster_message = convert::roster(&roster, &numbering, &colors);
                let view_message = sent.view(&view_message).then_some(view_message);
                let roster_message = sent.roster(&roster_message).then_some(roster_message);
                Published {
                    name: session.windows[window].name.clone(),
                    view,
                    roster,
                    numbering,
                    view_message,
                    roster_message,
                }
            })
            .collect();
        (published, noticed, focus, conversation_placements, zoom_writes, quick_terminal)
    };

    emit_views(published, cause);
    if let Some(changed) = quick_terminal {
        ffi::emit(&Event::new(event::Payload::QuickTerminalChanged(changed)));
    }
    // A follow thread can publish immediately after sync. The shell needs the new leaves first.
    let conversations =
        conversation::sync(&mut poison::lock(&SESSION, "session"), conversation_placements);
    super::zoom::send_focus_changes(zoom_writes);
    drop(publishing);
    conversations.publish();
    // Every change to an arrangement ends in a publish, including one to a tab no window shows,
    // so a watcher drawing the layout hears of each. Many publishes change nothing it draws;
    // telling it which would mean reading every daemon's sizes here.
    watch::publish(&Seen::Layout);

    tell_focus(focus);
    // After the view, so that a pane surfaced by this very publish has somewhere to be
    // painted before it is told it is no longer waiting on anyone.
    for pane in &noticed.settled {
        announce_state(pane);
    }
    // A pane this publish put on screen is a pane somebody can now see, so whatever it was
    // asking for it is asking no longer.
    for pane in &noticed.withdrawn {
        announce_attention(pane, Attend::Withdrawn);
    }
    read_what_is_looked_at();
    announce_asking();
    banners::announce();
    move_departed_parts();
}

fn emit_views(published: Vec<Published>, cause: &str) {
    if published
        .iter()
        .all(|window| window.view_message.is_none() && window.roster_message.is_none())
    {
        log::debug("publish.unchanged", fields! { "cause" => cause });
    }
    for window in published {
        window.emit(cause);
    }
}

/// One window's part of a publish, settled under the lock and sent after it.
struct Published {
    name: WindowName,
    view: View,
    roster: Roster,
    numbering: Numbering,
    /// None when the shell already has it.
    view_message: Option<ViewChanged>,
    roster_message: Option<RosterChanged>,
}

impl Published {
    /// Tells the shell, and the log, whatever of this window it has not been told yet.
    fn emit(self, cause: &str) {
        let Published { name, view, roster, numbering, view_message, roster_message } = self;
        // The shape, not the fact. "the view changed" is useless in a bug report and what it
        // changed to is the whole answer - a window rendering the wrong thing and a window
        // rendering nothing are one line apart here (`architecture.md`, the diagnostic log).
        if let Some(message) = view_message {
            let key = |key: &PaneKey| format!("{}@{}", key.pane, key.daemon);
            log::info(
                "view.published",
                fields! {
                    "cause" => cause,
                    "window" => name.to_string(),
                    "tab" => view.tab.as_ref().map(ToString::to_string).unwrap_or_default(),
                    "keyboard" => view.keyboard.as_ref().map(key).unwrap_or_default(),
                    "zoomed" => view.zoomed.as_ref().map(key).unwrap_or_default(),
                    "tree" => match &view.tree {
                        Some(tree) => tree.to_string(),
                        None => "(not yet published)".to_string(),
                    },
                    "machines" => view
                        .machines
                        .iter()
                        .map(|machine| machine.daemon.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                },
            );
            ffi::emit(&Event::new(event::Payload::ViewChanged(message)).for_window(name.as_str()));
        }
        if let Some(message) = roster_message {
            log::info(
                "roster.published",
                fields! {
                    "cause" => cause,
                    "window" => name.to_string(),
                    "tabs" => roster.tabs().count().to_string(),
                    "tabs_on_screen" => roster.tabs().filter(|tab| tab.on_screen).count().to_string(),
                    "panes" => roster.panes().count().to_string(),
                    "on_screen" => roster.panes().filter(|pane| pane.on_screen).count().to_string(),
                    "numbering" => describe_numbering(&numbering),
                },
            );
            ffi::emit(
                &Event::new(event::Payload::RosterChanged(message)).for_window(name.as_str()),
            );
        }
    }
}

/// Shows the roster or puts it away, and says what it settled on.
///
/// The write goes through `publish` like every other change, which is what gets it saved: the
/// arrangement is written down at the one moment composition is settled, and adding a second
/// place that remembers to save would be a second place that can forget.
pub(crate) fn toggle_sidebar(window: WindowId) {
    let (shown, name, presentation) = {
        let mut session = poison::lock(&SESSION, "session");
        let showing = &mut session.windows[window];
        showing.presentation.sidebar = !showing.presentation.sidebar;
        // Whatever Muster decided about the roster, the person just decided otherwise. Forgetting
        // that we opened it is what stops the last error clearing later and closing a roster
        // somebody deliberately reopened - or reopening one they deliberately put away.
        showing.opened_sidebar = false;
        (showing.presentation.sidebar, showing.name.clone(), showing.presentation.clone())
    };
    log::info("presentation.sidebar", fields! { "shown" => shown });
    announce_presentation(&name, &presentation);
    publish("sidebar");
}

/// Tells the shell what the window should be showing of itself.
///
/// Sent whole and sent on startup as well as on every change, so a shell holds no default of
/// its own. A shell that guessed would be a second answer to a question the core owns, and
/// the two would disagree the first time the default moved.
pub(super) fn announce_presentation(window: &WindowName, presentation: &Presentation) {
    ffi::emit(&presentation_event(window, presentation));
}

pub(super) fn presentation_event(window: &WindowName, presentation: &Presentation) -> Event {
    Event::new(event::Payload::PresentationChanged(PresentationChanged {
        sidebar: presentation.sidebar,
        sidebar_width: presentation.sidebar_width,
        hidden_collapsed: presentation.hidden_collapsed,
        needs_you_folded: presentation.needs_you_folded,
    }))
    .for_window(window.as_str())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn two_concurrent_sidebar_toggles_both_apply() {
        let _turn = crate::testing::fresh_session();
        let window = WindowId::default();
        let rounds = 50;
        let mut lost = 0;
        for _ in 0..rounds {
            let before = poison::lock(&SESSION, "session").windows[window].presentation.sidebar;
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let other = Arc::clone(&barrier);
            let thread = std::thread::spawn(move || {
                other.wait();
                toggle_sidebar(window);
            });
            barrier.wait();
            toggle_sidebar(window);
            thread.join().unwrap();
            let after = poison::lock(&SESSION, "session").windows[window].presentation.sidebar;
            if after != before {
                lost += 1;
            }
        }
        assert_eq!(lost, 0, "lost one of two concurrent sidebar toggles in {lost}/{rounds} rounds");
    }
}
