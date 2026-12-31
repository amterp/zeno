//! Handling daemon follower notices: bootstraps, incremental changes, restarts, closed parents,
//! callsign sharing, and partner refresh progress.

use std::collections::BTreeSet;
use std::sync::Arc;

use zeno_core::attention::GroupKey;
use zeno_core::canvas::CanvasKind;
use zeno_core::composition::{DaemonId, PaneKey};
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::helpers;
use zeno_core::intent::{BackendChannel, BackendIntent};
use zeno_core::mirror::backend::{PaneId, TabId};
use zeno_core::mirror::{Change, Health, Mirror, Restart, Restored};
use zeno_core::problems::Severity;
use zeno_daemon_client::follow::Notice;

use crate::proto::{ClipboardWrite, Event, PasteHeld, event};
use crate::watch::{self, Seen};
use crate::{ffi, watchdog};

use super::{
    Keyboard, SESSION, Window, announce_asking, announce_attention, announce_groups,
    announce_state, app_gone, ask_for_bridges_again, attended, cancel_all_images,
    cancel_closed_images, catch_up_tab_color, catch_up_tab_colors, catch_up_tab_names,
    catch_up_tab_trees, clear_problem, clipboard_writes_allowed, conversation, health,
    human_noticed, now_ms, partners, publish, raise_problem, reconcile, release_closed_forwards,
    report_again, requiet_every_helper, requiet_helpers_of, restore_late,
    settle_what_every_window_shows, show_what_each_window_was_asked_for, ssh_latency, submit,
    unconfirmed_panes, workspace_sync,
};

/// Notes where `tab` stood in the window holding it, right before `reconcile` drops it.
/// `TabRemoved` arrives before `PaneRemoved` for the tab's panes, so [`note_closed_in`] reads
/// this back when those panes arrive.
fn note_tab_removed(tab: &TabId) {
    let mut session = poison::lock(&SESSION, "session");
    let Some(window) = session.window_holding(tab) else { return };
    if let Some(place) =
        super::window::ClosedTabPlace::of(&session.windows[window].composition, tab)
    {
        session.windows[window].removed_tab_places.insert(tab.clone(), place);
    }
}

/// Notes which window showed a pane its daemon has just said it remembers closing. Asked before
/// the close is reconciled, while a window still holds the pane's tab (or using the place saved
/// when `TabRemoved` arrived just before this event).
fn note_closed_in(daemon: &DaemonId, pane: &PaneId) {
    let now_ms = now_ms();
    let mut session = poison::lock(&SESSION, "session");
    let mut remembered = BTreeSet::new();
    let mut remembered_tabs = BTreeSet::new();
    let mut tab = None;
    for (id, backend) in &session.backends {
        let mirror = poison::lock(&backend.mirror, "mirror");
        for closed in mirror.closed(now_ms) {
            remembered.insert(closed.id.clone());
            remembered_tabs.insert(closed.tab.clone());
            if id == daemon && closed.id == *pane {
                tab = Some(closed.tab.clone());
            }
        }
    }
    let showing = tab.as_ref().and_then(|tab| {
        session.window_holding(tab).map(|window| {
            let place =
                super::window::ClosedTabPlace::of(&session.windows[window].composition, tab)
                    .or_else(|| session.windows[window].removed_tab_places.get(tab).cloned());
            (window, place)
        })
    });
    for window in session.windows.values_mut() {
        window.closed_here.retain(|closed| remembered.contains(closed));
        window.closed_tab_places.retain(|closed, _| remembered.contains(closed));
        window.removed_tab_places.retain(|closed_tab, _| remembered_tabs.contains(closed_tab));
    }
    if let Some((window, place)) = showing {
        session.windows[window].closed_here.insert(pane.clone());
        if let Some(place) = place {
            session.windows[window].closed_tab_places.insert(pane.clone(), place);
        }
    }
}

/// Tells each followed daemon the callsigns every other one holds, or remembers for a pane a
/// reopen can bring back, for the next pane it makes to be drawn none of them: `otter` then
/// means one pane wherever it is typed, and `otter@devenv` is needed only for panes made while
/// their machines were not both followed.
fn share_callsigns() {
    let now_ms = now_ms();
    let held: Vec<(Arc<dyn BackendChannel>, BTreeSet<String>)> = {
        let session = poison::lock(&SESSION, "session");
        session
            .backends
            .values()
            .map(|backend| {
                let mirror = poison::lock(&backend.mirror, "mirror");
                let open = mirror.panes().filter_map(|pane| pane.callsign.clone());
                let remembered = mirror.closed(now_ms).map(|closed| closed.callsign.clone());
                let callsigns = open.chain(remembered).filter(|callsign| !callsign.is_empty());
                let callsigns = callsigns.collect();
                (Arc::clone(&backend.channel), callsigns)
            })
            .collect()
    };
    for (at, (channel, _)) in held.iter().enumerate() {
        let elsewhere: BTreeSet<&String> = held
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != at)
            .flat_map(|(_, (_, callsigns))| callsigns)
            .collect();
        channel.callsigns_elsewhere(elsewhere.into_iter().cloned().collect());
    }
}

/// Turns what one daemon said into a log line and, where the window renders it, an event.
///
/// The whole of D's answer to "agent states are the point": every pane's transitions reach
/// the log, and the attached one's reaches the chrome. Which pane the window is showing is
/// the shell's business, so every pane is sent and the shell decides.
pub(super) fn announce(daemon: &DaemonId, notice: Notice) {
    match notice {
        Notice::CanvasEvent { pane, revision, name, data_json } => {
            return emit_canvas_event(daemon, &pane, revision, name, data_json);
        }
        Notice::RunCoreAction(asked) => return run_core_action(daemon, asked),
        Notice::TakeCanvasScreenshot(asked) => return take_canvas_screenshot(daemon, asked),
        Notice::ScrollCanvas(asked) => return scroll_canvas(daemon, asked),
        Notice::TakeWindowScreenshot(asked) => return take_window_screenshot(daemon, asked),
        Notice::WindowAsked(asked) => return do_for_program(daemon, asked),
        Notice::RemoteLog(time) => return watchdog::remote_log(daemon, time),
        Notice::RoundTrip(took) => return ssh_latency::measured(daemon, took),
        Notice::InputWritten { pane, sent_at_ns } => {
            return watchdog::input_written(&PaneKey::new(daemon, &pane), sent_at_ns);
        }
        Notice::ProcessesReplaced { .. } => cancel_all_images(daemon),
        Notice::CopiesChanged(copies) => return crate::copies::changed(&copies),
        Notice::Bootstrapped { changes, unreadable } => {
            announce_bootstrap(daemon, changes, unreadable);
            super::daemon_overlays::connected(daemon);
            release_closed_forwards(daemon, None);
            super::link_rules::changed(daemon);
            super::overlays::link_rules_changed();
        }
        Notice::Changed(change @ Change::PaneTitleChanged) => {
            return publish::publish_title_change(change.kind());
        }
        Notice::Changed(Change::WorkspaceChanged) => {
            return workspace_sync::heard(daemon, false);
        }
        Notice::Changed(change) => {
            if matches!(change, Change::PaneRelabelled(_) | Change::PaneRemoved { .. }) {
                let session = poison::lock(&SESSION, "session");
                if super::window_floats::unsettled(&session) {
                    workspace_sync::settle_floats_later(&session);
                }
            }
            if let Change::TabAdded(tab) | Change::TabRelabelled(tab) | Change::TabRecolored(tab) =
                &change
            {
                super::spanning_tabs::remember_tab_metadata(daemon, Some(tab));
            }
            if let Some(event) = canvas_change(daemon, &change) {
                if change.republishes() {
                    publish(change.kind());
                }
                ffi::emit(&event);
                return;
            }
            if let Change::TabRemoved(tab) = &change {
                note_tab_removed(tab);
            }
            if let Change::PaneRemoved { pane, .. } = &change {
                note_closed_in(daemon, pane);
            }
            // Two questions, not one. Composition is reconciled when something it names may
            // have moved; the view and the roster are republished whenever they would read
            // differently - and a pane's name is in the roster without being anywhere
            // composition can see.
            if change.moves_structure() {
                reconcile(daemon);
                catch_up_tab_trees(daemon);
            }
            if change.republishes() {
                publish(change.kind());
            }
            // A pane moved into a tab another machine holds makes a nameless part of it here,
            // which takes the tab's name now rather than at this machine's next reconnect.
            if matches!(change, Change::TabAdded(_)) {
                catch_up_tab_names(daemon);
            }
            if let Change::TabAdded(tab) | Change::TabRecolored(tab) = &change {
                catch_up_tab_color(tab);
            }
            if let Change::PaneRemoved { pane, called, closing } = &change {
                tell_closed_parent(daemon, pane, called.as_deref(), *closing);
                release_closed_forwards(daemon, Some(pane));
            }
            if matches!(change, Change::PaneAdded(_) | Change::PaneRemoved { .. }) {
                share_callsigns();
            }
            // A helper reopened after its parent ended is told so, as one found at a bootstrap is.
            if matches!(change, Change::PaneAdded(_)) {
                tell_closed_parents();
                unconfirmed_panes::seen(daemon);
            }
            report(daemon, &change);
            if change == Change::PluginLinkRulesChanged {
                super::link_rules::changed(daemon);
                super::overlays::link_rules_changed();
            }
        }
        Notice::Stale { detail } => {
            if !super::is_remote(daemon) {
                crate::copies::changed(&[]);
            }
            announce_stale(daemon, detail);
        }
        Notice::Reconnected => {
            log::info("backend.reconnected", fields! { "daemon" => daemon.to_string() });
            health(daemon, Health::Connected, "");
            report_again(daemon);
            ask_for_bridges_again(daemon);
            look_at_its_app_again(daemon);
        }
    }
    announce_asking();
}

fn run_core_action(daemon: &DaemonId, asked: zeno_daemon_client::control::CoreActionAsked) {
    // Off the daemon's reader thread, which the action's own requests to this daemon
    // are answered on.
    let running = daemon.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("zeno-core-action-{daemon}"))
        .spawn(move || crate::handler::run_for_program(&running, asked));
    if let Err(error) = spawned {
        log::warn(
            "core_action.unstarted",
            fields! {
                "daemon" => daemon.to_string(),
                "error" => error.to_string(),
                "impact" => "a program's core action was not run, and the program is \
                             told it may have run once the daemon's wait runs out",
                "check" => "how many threads this process has; the system refused one",
            },
        );
    }
}

/// Takes a picture a program asked `daemon` for, off the daemon's reader thread, which waits on
/// nothing the shell does.
fn take_canvas_screenshot(
    daemon: &DaemonId,
    asked: zeno_daemon_client::control::CanvasScreenshotAsked,
) {
    let taking = daemon.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("zeno-canvas-screenshot-{daemon}"))
        .spawn(move || {
            let pane = PaneId::new(&asked.ask.pane);
            let taken = crate::asks::take_canvas(&taking, &pane, asked.ask.full_page)
                .map(|shot| (shot.png, shot.width_px, shot.height_px));
            asked.answer(taken);
        });
    if let Err(error) = spawned {
        log::warn(
            "canvas_screenshot.unstarted",
            fields! {
                "daemon" => daemon.to_string(),
                "error" => error.to_string(),
                "impact" => "a program's canvas screenshot was not taken, and the program is \
                             told so once the daemon's wait runs out",
                "check" => "how many threads this process has; the system refused one",
            },
        );
    }
}

/// Scrolls a canvas a program asked `daemon` to, off the daemon's reader thread.
fn scroll_canvas(daemon: &DaemonId, asked: zeno_daemon_client::control::CanvasScrollAsked) {
    let scrolling = daemon.clone();
    let spawned =
        std::thread::Builder::new().name(format!("zeno-canvas-scroll-{daemon}")).spawn(move || {
            let pane = PaneId::new(&asked.ask.pane);
            let scrolled =
                zeno_core::canvas::CanvasScroll::parse(&asked.ask.to, asked.ask.by_pages)
                    .and_then(|to| crate::asks::scroll_canvas(&scrolling, &pane, to))
                    .map(|at| zeno_daemon_client::control::ScrolledTo {
                        y_css_px: at.y_css_px,
                        height_css_px: at.height_css_px,
                        visible_css_px: at.visible_css_px,
                    });
            asked.answer(scrolled);
        });
    if let Err(error) = spawned {
        log::warn(
            "canvas_scroll.unstarted",
            fields! {
                "daemon" => daemon.to_string(),
                "error" => error.to_string(),
                "impact" => "a program's canvas scroll was not done, and the program is told it \
                             may have been once the daemon's wait runs out",
                "check" => "how many threads this process has; the system refused one",
            },
        );
    }
}

/// Takes a picture of a window a program asked `daemon` for, off the daemon's reader thread.
fn take_window_screenshot(
    daemon: &DaemonId,
    asked: zeno_daemon_client::control::WindowScreenshotAsked,
) {
    let spawned = std::thread::Builder::new()
        .name(format!("zeno-window-screenshot-{daemon}"))
        .spawn(move || {
            let taken = crate::handler::screenshot_window_for_program(&asked.ask.window);
            asked.answer(taken.map(|shot| zeno_daemon_client::control::WindowPicture {
                png: shot.png,
                width_px: shot.width_px,
                height_px: shot.height_px,
                width_points: shot.width_points,
                height_points: shot.height_points,
            }));
        });
    if let Err(error) = spawned {
        log::warn(
            "window_screenshot.unstarted",
            fields! {
                "daemon" => daemon.to_string(),
                "error" => error.to_string(),
                "impact" => "a program's window screenshot was not taken, and the program is \
                             told so once the daemon's wait runs out",
                "check" => "how many threads this process has; the system refused one",
            },
        );
    }
}

/// Moves a canvas's page or opens a URL a program asked `daemon` for, off the daemon's reader
/// thread: a URL on that machine's loopback is forwarded here first, over SSH.
fn do_for_program(daemon: &DaemonId, asked: zeno_daemon_client::control::WindowAsked) {
    let doing = daemon.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("zeno-window-ask-{daemon}"))
        .spawn(move || crate::handler::do_for_program(&doing, asked));
    if let Err(error) = spawned {
        log::warn(
            "window_ask.unstarted",
            fields! {
                "daemon" => daemon.to_string(),
                "error" => error.to_string(),
                "impact" => "a program's ask to move a canvas's page or open a URL was not done, \
                             and the program is told it may have been once the daemon's wait \
                             runs out",
                "check" => "how many threads this process has; the system refused one",
            },
        );
    }
}

/// The daemon that answers now may have taken over from the one last looked at.
fn look_at_its_app_again(daemon: &DaemonId) {
    let here = {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(daemon).and_then(|backend| backend.here.clone())
    };
    if let Some(here) = here {
        app_gone::look_later(here);
    }
}

fn announce_stale(daemon: &DaemonId, detail: String) {
    // Deliberately not a detach. A stale daemon is one Zeno expects back, and its
    // regions are the last true thing anyone knows about it - closing them would
    // empty the window every time a laptop's lid shut (`architecture.md`,
    // degradation).
    log::warn(
        "backend.stale",
        fields! {
            "daemon" => daemon.to_string(),
            "detail" => detail.clone(),
            "impact" => "panes keep rendering and the agent states shown are now a \
                         guess about the present",
            "check" => "whether the daemon is still running, and for a remote one \
                        whether the tunnel is up",
        },
    );
    // What the mirror says rather than `stale` outright, so the shell and `zeno window`
    // read one word: a daemon this window never held a session with is `disconnected`.
    let said = {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(daemon).map(|backend| {
            let mirror = poison::lock(&backend.mirror, "mirror");
            (mirror.health(), mirror.health_detail().to_string())
        })
    };
    let (now, detail) = said.unwrap_or((Health::Stale, detail));
    health(daemon, now, &detail);
    // What a window draws can depend on whether a machine answers: a zoom on panes only this
    // machine runs is not drawn while it is away (`spanning::live_zoom`). Unchanged views are
    // not sent again.
    publish("stale");
    ssh_latency::disconnected(daemon);
    // A daemon that is away cannot hear what happens to its overlays, and reattaching brings a
    // fresh snapshot rather than what was clicked meanwhile. Its identity goes too, and the next
    // connection asks it again (`daemon_overlays::connected`).
    super::daemon_overlays::disconnected(daemon);
    super::overlays::detached(daemon);
}

fn announce_bootstrap(daemon: &DaemonId, changes: Vec<Change>, unreadable: usize) {
    log::info(
        "mirror.bootstrap",
        fields! {
            "daemon" => daemon.to_string(),
            "changes" => changes.len().to_string(),
            "unreadable" => unreadable.to_string(),
        },
    );
    if unreadable > 0 {
        log::warn(
            "mirror.tabs_unreadable",
            fields! {
                "daemon" => daemon.to_string(),
                "count" => unreadable.to_string(),
                "impact" => "these tabs are not drawn, and neither are their panes",
                "check" => "a daemon of this protocol never sends a tree that does not \
                            read, so this is a bug on one side or the other - the \
                            daemon's log for the snapshot, and the protocol versions \
                            the two sides were built with",
            },
        );
    }
    // A bootstrap replaces the whole picture, so anything composition names may have
    // gone in the gap it was rebuilt across.
    super::spanning_tabs::remember_tab_metadata(daemon, None);
    reconcile(daemon);
    publish("bootstrap");
    health(daemon, Health::Connected, "");
    partners::dirty();
    catch_up_tab_names(daemon);
    catch_up_tab_colors(daemon);
    catch_up_tab_trees(daemon);
    for change in &changes {
        if let Change::PaneRemoved { pane, called, closing } = change {
            tell_closed_parent(daemon, pane, called.as_deref(), *closing);
        }
    }
    tell_closed_parents();
    share_callsigns();
    unconfirmed_panes::seen(daemon);
    workspace_sync::heard(daemon, true);
    // A pane closed and reopened while this window was away is the same pane to the snapshot,
    // and no removal of it is reported.
    cancel_closed_images(daemon);
    for change in changes {
        if let Some(event) = canvas_change(daemon, &change) {
            ffi::emit(&event);
        } else {
            report(daemon, &change);
        }
    }
}

fn emit_canvas_event(
    daemon: &DaemonId,
    pane: &PaneId,
    revision: u64,
    name: String,
    data_json: String,
) {
    ffi::emit(&Event::new(event::Payload::CanvasEvent(crate::proto::CanvasEvent {
        daemon_id: daemon.to_string(),
        pane_id: pane.to_string(),
        revision,
        name,
        data_json,
    })));
}

fn canvas_change(daemon: &DaemonId, change: &Change) -> Option<Event> {
    canvas_change_with(
        daemon,
        change,
        pane_is_url_canvas,
        super::canvas_navigation::release_page_forwards,
    )
}

fn pane_is_url_canvas(daemon: &DaemonId, pane: &PaneId) -> bool {
    let session = poison::lock(&SESSION, "session");
    session.backends.get(daemon).is_some_and(|backend| {
        let mirror = poison::lock(&backend.mirror, "mirror");
        mirror
            .pane(pane)
            .and_then(|pane| pane.kind.canvas())
            .is_some_and(|canvas| canvas.info.kind == CanvasKind::Url)
    })
}

fn canvas_change_with(
    daemon: &DaemonId,
    change: &Change,
    is_url: impl FnOnce(&DaemonId, &PaneId) -> bool,
    release: impl FnOnce(&DaemonId, &PaneId),
) -> Option<Event> {
    let Change::CanvasChanged { pane, revision, reset } = change else { return None };
    // A daemon-side write (such as a plugin's zeno.canvas.write) bypasses the window's write
    // handler; if the canvas is no longer a URL canvas, release any page forwards it held.
    if !is_url(daemon, pane) {
        release(daemon, pane);
    }
    Some(Event::new(event::Payload::CanvasChanged(crate::proto::CanvasChanged {
        daemon_id: daemon.to_string(),
        pane_id: pane.to_string(),
        revision: *revision,
        reset: *reset,
    })))
}

fn report(daemon: &DaemonId, change: &Change) {
    if let Change::FinishedUnseen { pane, unseen } = change {
        log::info(
            "agent.finished_unseen",
            fields! {
                "daemon" => daemon.to_string(),
                "pane" => pane.to_string(),
                "unseen" => *unseen,
            },
        );
    }
    if let Change::AgentStateChanged { pane, from, to } = change {
        log::info(
            "agent.state",
            fields! {
                "daemon" => daemon.to_string(),
                "pane" => pane.to_string(),
                "from" => from.as_str(),
                "to" => to.as_str(),
            },
        );
    }

    if let Change::Restored(restored) = change {
        restored_from_disk(daemon, restored);
    }
    if let Change::Restarted(restart) = change {
        restarted(daemon, restart);
    }
    if let Change::RestartSettled = change {
        clear_problem(
            &format!("restarted:{daemon}"),
            "every agent the restart stopped is back or its pane closed, and the machine holds \
             panes again",
        );
    }
    if let Change::ClipboardWrite { pane, text } = change {
        let allowed = clipboard_writes_allowed();
        log::info(
            "clipboard.write",
            fields! {
                "daemon" => daemon.to_string(),
                "pane" => pane.to_string(),
                "characters" => text.chars().count().to_string(),
                "allowed" => allowed.to_string(),
            },
        );
        if allowed {
            ffi::emit(&Event::new(event::Payload::ClipboardWrite(ClipboardWrite {
                daemon_id: daemon.to_string(),
                pane_id: pane.to_string(),
                text: text.clone(),
            })));
        }
    }
    if let Change::PasteHeld { pane, text } = change {
        log::info(
            "paste.held",
            fields! {
                "daemon" => daemon.to_string(),
                "pane" => pane.to_string(),
                "characters" => text.chars().count().to_string(),
            },
        );
        ffi::emit(&Event::new(event::Payload::PasteHeld(PasteHeld {
            daemon_id: daemon.to_string(),
            pane_id: pane.to_string(),
            text: text.clone(),
        })));
    }

    // What the painting watch words a silent pane's warning by. Recorded and nothing more, as
    // every call into the watch is (`watchdog`, its lock rule).
    if let Change::AgentDescribed(pane) | Change::PaneAdded(pane) = change {
        let key = PaneKey::new(daemon, pane);
        let reader = poison::lock(&SESSION, "session").not_reading(&key);
        watchdog::stopped_reading(&key, reader);
    }

    // Recorded before anything is announced, because it is what the announcement depends on.
    // The lock is let go before anything is emitted, on the same terms as `announce_state`
    // below: emitting reaches the shell, the shell reacts by dispatching, and a dispatch
    // arriving while this held the session would deadlock against it on the same thread.
    let attended = attended(daemon, change);
    if let Some((pane, attend)) = attended {
        announce_attention(&pane, attend);
    }
    requiet_helpers_of(change);
    if let Change::HumanNoticed(group) = change {
        human_noticed(daemon, group);
        announce_groups();
    }
    announce_daemon_metadata(daemon, change);

    if let Some(pane) = change.announces_agent_state() {
        announce_state(&PaneKey::new(daemon, pane));
    }
    // A bell never asks for anybody. It marks the pane, and only the first one nobody has
    // heard changes the mark, so only that one is announced: a shell holding Tab rings for
    // every keystroke.
    if let Change::Rang(pane) = change {
        let key = PaneKey::new(daemon, pane);
        let marked = poison::lock(&SESSION, "session").attention.bell(&key);
        if marked {
            announce_state(&key);
        }
    }
    if let Change::PaneRemoved { pane, .. } = change {
        // By what the record holds now rather than by name: the pane may already have been
        // reopened in its place, with an upload of its own under way.
        cancel_closed_images(daemon);
        watch::publish(&Seen::Closed(PaneKey::new(daemon, pane)));
    }
}

fn announce_daemon_metadata(daemon: &DaemonId, change: &Change) {
    match change {
        Change::MessagingChanged => {
            partners::changed_on(daemon);
            conversation::messaging_changed();
        }
        Change::HumanNoticed(group) => {
            partners::noticed(&GroupKey { daemon: daemon.clone(), group: group.clone() });
        }
        Change::PaneAdded(_) | Change::PaneRemoved { .. } => partners::dirty(),
        Change::PluginActionsChanged => {
            ffi::emit(&Event::new(event::Payload::PluginActionsChanged(
                crate::proto::PluginActionsChanged {},
            )));
        }
        _ => {}
    }
}

pub(crate) fn partner_refresh_progress(daemon: &str) -> (u64, u64) {
    partners::progress(daemon)
}

pub(crate) fn partner_notice_progress(daemon: &str, group: &str) -> u64 {
    partners::notice_progress(daemon, group)
}

/// What a daemon said when it finished putting back what it held before it last stopped.
///
/// Nothing asks a restoring daemon for a first tab, because its tabs are on their way; so this
/// is where that ask happens, if the window is still empty now that they have arrived. It is
/// also when a daemon that answered after the window opened gets its saved places back, since
/// only now has it described every tab it holds, and when a parent it did not bring back is known
/// to have closed.
fn restored_from_disk(daemon: &DaemonId, restored: &Restored) {
    log::info(
        "daemon.restored",
        fields! {
            "daemon" => daemon.to_string(),
            "lost_tabs" => restored.lost_tabs.len().to_string(),
            "lost_panes" => restored.lost_panes.len().to_string(),
        },
    );
    restore_late(daemon);
    tell_closed_parents();
    requiet_every_helper();
    if restored.saving_stopped {
        log::warn(
            "daemon.saving_stopped",
            fields! {
                "daemon" => daemon.to_string(),
                "impact" => "the daemon has stopped writing down its tabs and panes, so if it \
                             stops, what changed from now on does not come back",
                "check" => "the daemon's own log, which says why it could not save - most \
                            often a full or read-only disk",
            },
        );
    }
    if poison::lock(&SESSION, "session").windows.values().any(Window::is_open) {
        settle_what_every_window_shows();
        // Off the daemon's reader thread: going to a hidden pane asks this daemon to show its
        // tab and waits for the answer, which this thread is the one to read.
        let spawned = std::thread::Builder::new()
            .name(format!("zeno-show-{daemon}"))
            .spawn(show_what_each_window_was_asked_for);
        if let Err(error) = spawned {
            log::warn(
                "window.show.unstarted",
                fields! {
                    "daemon" => daemon.to_string(),
                    "error" => error.to_string(),
                    "impact" => "a window opened onto a tab or pane on this machine stays where \
                                 it is until another machine finishes attaching",
                    "check" => "how many threads this process has; the system refused one",
                },
            );
        }
    }
}

/// Says that a daemon answering is a new run, and what that cost the panes it held.
///
/// A warning rather than an error: nothing is broken now, and the roster is not forced open over
/// somebody's work. It stands while the restart needs somebody, and a `RestartSettled` takes it
/// down.
fn restarted(daemon: &DaemonId, restart: &Restart) {
    log::warn(
        "daemon.restarted",
        fields! {
            "daemon" => daemon.to_string(),
            "started_again" => restart.started_again.to_string(),
            "lost" => restart.lost.len().to_string(),
            "resumed" => restart.resumed.iter().map(|(pane, _, agent)| format!("{pane}:{agent}")).collect::<Vec<_>>().join(" "),
            "stopped" => restart.stopped.iter().map(|(pane, _, agent)| format!("{pane}:{agent}")).collect::<Vec<_>>().join(" "),
            "impact" => "every process in its panes is new: shells start again in their \
                         directories, and an agent runs again only where the daemon resumed it",
            "check" => "why the daemon stopped, in its own log beside its socket; a crash \
                        there is a bug",
        },
    );
    raise_problem(
        &format!("restarted:{daemon}"),
        Severity::Warning,
        &restart.describe(daemon.as_str()),
    );
}

/// Tells every other daemon holding helpers of `parent`, which `daemon` just closed, that it has
/// closed: a helper's daemon cannot see a parent on another machine close, and a window attached
/// to both can (MIP-7, section 6; Fencil: helpers-close-with-maker). `daemon` freed its own helpers
/// as the parent closed.
///
/// Not while `daemon` may bring the parent back: it closes every pane as it stops, and holds none
/// as it starts again. [`tell_closed_parents`] says so later of one that does not come back.
pub(super) fn tell_closed_parent(
    daemon: &DaemonId,
    parent: &PaneId,
    called: Option<&str>,
    closing: Option<zeno_core::mirror::backend::Closing>,
) {
    let holding: Vec<DaemonId> = {
        let session = poison::lock(&SESSION, "session");
        let mirrors = session.mirrors();
        let closed = |held: &Mirror| held.is_complete() && !held.holds_pane(parent);
        if !mirrors.get(daemon).is_some_and(|held| closed(held)) {
            return;
        }
        mirrors
            .iter()
            .filter(|(other, _)| **other != daemon)
            .filter(|(_, mirror)| {
                mirror
                    .panes()
                    .any(|pane| pane.parent.as_ref() == Some(parent) && !pane.parent_closed)
            })
            .map(|(other, _)| (*other).clone())
            .collect()
    };
    for other in holding {
        free_helpers(&other, parent, called, closing);
    }
}

/// Tells each daemon holding helpers whose parent no daemon holds that the parent has closed, as a
/// window that saw it would have: one closed while no window was open, or while this one could
/// not see its machine. A parent its own daemon no longer remembers is named by its id.
fn tell_closed_parents() {
    let closed = {
        let session = poison::lock(&SESSION, "session");
        let attaching = session.attaching();
        let mirrors = session.mirrors();
        let followed = mirrors.iter().map(|(daemon, mirror)| (*daemon, Some(&**mirror)));
        let machines = followed.chain(attaching.iter().map(|daemon| (daemon, None)));
        helpers::closed_parents(machines, now_ms())
    };
    for closed in closed {
        free_helpers(&closed.untold, &closed.parent, closed.called.as_deref(), closed.closing);
    }
}

/// [`tell_closed_parents`] on a thread of its own, for a caller that cannot wait for the daemons it
/// tells to answer.
pub(super) fn tell_closed_parents_later() {
    let spawned = std::thread::Builder::new()
        .name("zeno-closed-parents".to_string())
        .spawn(tell_closed_parents);
    if let Err(error) = spawned {
        log::warn(
            "helper.parent_closed_unstarted",
            fields! {
                "error" => error.to_string(),
                "impact" => "a helper whose parent was on a machine taken out of the config runs \
                             on until the next pane opens",
                "check" => "how many threads this process has; the system refused one",
            },
        );
    }
}

fn free_helpers(
    daemon: &DaemonId,
    parent: &PaneId,
    called: Option<&str>,
    closing: Option<zeno_core::mirror::backend::Closing>,
) {
    // It names helpers by their parent and moves no keyboard, so any window can send it.
    let window = poison::lock(&SESSION, "session").front;
    let intent = BackendIntent::ParentClosed {
        parent: parent.clone(),
        called: called.map(str::to_string),
        closing,
    };
    if let Err(refusal) = submit(window, daemon, &intent, Keyboard::StaysPut) {
        log::warn(
            "helper.parent_closed_untold",
            fields! {
                "daemon" => daemon.to_string(),
                "parent" => parent.to_string(),
                "detail" => refusal.to_string(),
                "impact" => "the parent's helpers on that machine stay quiet with nobody left to \
                             hear from them, and the person is not told they are still running",
                "check" => "whether that machine's daemon is older than protocol 1.6, which \
                            cannot be told; the next window to open tries again",
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn a_bootstrap_passes_a_canvas_reset_to_the_shell() {
        use prost::Message;

        static RECEIVED: Mutex<Option<crate::proto::CanvasChanged>> = Mutex::new(None);

        extern "C" fn on_event(bytes: *const u8, len: usize) {
            // SAFETY: the seam owns the bytes and keeps them live for this call.
            let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
            if let Ok(Event { payload: Some(event::Payload::CanvasChanged(changed)), .. }) =
                Event::decode(bytes)
            {
                *RECEIVED.lock().unwrap() = Some(changed);
            }
        }

        let _turn = crate::testing::fresh_session();
        ffi::zeno_set_event_callback(Some(on_event));
        announce(
            &DaemonId::new("local"),
            Notice::Bootstrapped {
                changes: vec![Change::CanvasChanged {
                    pane: PaneId::new("p1"),
                    revision: 7,
                    reset: true,
                }],
                unreadable: 0,
            },
        );
        ffi::zeno_set_event_callback(None);
        let changed = RECEIVED.lock().unwrap().take().expect("the shell received the reset");
        assert_eq!(changed.daemon_id, "local");
        assert_eq!(changed.pane_id, "p1");
        assert_eq!(changed.revision, 7);
        assert!(changed.reset);
    }

    #[test]
    fn a_canvas_rewritten_away_from_url_releases_page_forwards() {
        let daemon = DaemonId::new("devenv");
        let pane = PaneId::new("p1");
        let change = Change::CanvasChanged { pane: pane.clone(), revision: 2, reset: false };

        let mut released = Vec::new();
        assert!(
            canvas_change_with(
                &daemon,
                &change,
                |_, _| true,
                |d, p| released.push((d.clone(), p.clone())),
            )
            .is_some()
        );
        assert!(released.is_empty(), "a URL canvas still owns its page forwards");

        assert!(
            canvas_change_with(
                &daemon,
                &change,
                |_, _| false,
                |d, p| released.push((d.clone(), p.clone())),
            )
            .is_some()
        );
        assert_eq!(released, vec![(daemon, pane)]);
    }
}
