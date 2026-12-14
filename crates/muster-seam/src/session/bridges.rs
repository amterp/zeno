//! Pane bridge lifecycle, dark-pane tracking, respawn policy, reattach, and restart baselines.

use std::collections::BTreeSet;
use std::sync::Mutex;

use muster_core::composition::{DaemonId, PaneKey};
use muster_core::diagnostics::{clock, log, poison};
use muster_core::fields;
use muster_core::mirror::backend::{PaneId, TabId};
use muster_core::respawn::{self, Decision, Ended, Ending};
use muster_core::typeable::Ask;

use crate::proto::{Event, PaneTypeable, event};
use crate::{ffi, watchdog};

use super::{LOCAL, SESSION, Session, WindowId, publish, require_terminal};

impl Session {
    /// How many times `window` has replaced this pane's bridge (`Window::bridge_baselines`).
    pub(super) fn bridge_restarts(&self, window: WindowId, key: &PaneKey) -> u32 {
        let baseline = self.windows[window].bridge_baselines.get(key).copied().unwrap_or(0);
        self.respawns.restarts(key).saturating_sub(baseline)
    }

    /// Gives each open window's newly arrived panes a baseline, and drops the baselines of panes
    /// it no longer holds, so one that comes back later starts afresh.
    ///
    /// Before any view is built, because a view reports against the baseline, and on every
    /// publish, because a pane arrives in a window more ways than one: its tab moved here, it was
    /// dragged into one of this window's tabs, or the window opened onto it.
    pub(super) fn rebase_bridge_counts(&mut self) {
        let held: Vec<(WindowId, BTreeSet<PaneKey>)> = {
            let mirrors = self.mirrors();
            self.windows
                .iter()
                .filter(|(_, window)| window.is_open())
                .map(|(id, window)| {
                    let tabs: BTreeSet<&TabId> =
                        window.composition.tabs().map(|tab| &tab.id).collect();
                    let panes = mirrors
                        .iter()
                        .flat_map(|(daemon, mirror)| {
                            mirror
                                .panes()
                                .filter(|pane| tabs.contains(&pane.tab))
                                .map(|pane| PaneKey::new(daemon, &pane.id))
                        })
                        .collect();
                    (id, panes)
                })
                .collect()
        };
        for (window, panes) in held {
            let baselines: Vec<(PaneKey, u32)> = panes
                .iter()
                .filter(|key| !self.windows[window].bridge_baselines.contains_key(*key))
                .map(|key| (key.clone(), self.respawns.restarts(key)))
                .collect();
            let held = &mut self.windows[window].bridge_baselines;
            held.retain(|key, _| panes.contains(key));
            held.extend(baselines);
        }
    }
}

/// Takes the shell's word that nothing is painting a pane, and starts another bridge if the
/// pane is still there to paint.
///
/// The shell knows one thing the core cannot see - its own subprocess ended - and the core
/// knows the one place to look it up. A pane the daemon has dropped disappears from the window
/// here. A pane it still holds gets a replacement, which is what a laptop swapping ethernet for
/// wifi needs: the ssh under every devenv pane dies with the route, and until this the panes
/// stayed on screen showing a dead terminal until somebody relaunched Muster.
///
/// `process_alive` is what separates the two things a surface ending can mean. False is the
/// bridge exiting on its own, which is the case worth replacing. True is Muster tearing the
/// surface down - the pane left the window, or its surface is being rebuilt - and starting
/// another bridge for that would be racing the one that is about to start.
///
/// It does *not* separate "the connection blinked" from "the pane is gone", which is what the
/// card that asked for this expected of it: a bridge whose pane closed exits on its own too.
/// The mirror answers that, and the interval between exits answers the harder question of
/// whether replacing it is going to help (`muster_core::respawn`).
pub(crate) fn bridge_exited(daemon: &str, pane: &str, process_alive: bool) {
    let daemon = DaemonId::new(if daemon.is_empty() { LOCAL } else { daemon });
    log::info(
        "bridge.exited.reported",
        fields! {
            "daemon" => daemon.to_string(),
            "pane" => pane.to_string(),
            "process_alive" => process_alive.to_string(),
        },
    );
    let key = PaneKey::new(&daemon, &PaneId::new(pane));
    super::copy_mode::clear_pane(&key);
    if process_alive {
        // The wait starts again. A pane keeps its link while its surface is thrown away and
        // built again, so the replacement bridge has to attach too - and a replacement that
        // never arrives is the same dark pane, which is the case `bridge_link` names as the
        // reason its accept loop runs more than once. Not an ask: this notice can arrive after
        // the new surface's start was reported, and must not take that start back.
        if require_terminal(&daemon, &key.pane).is_ok() {
            watchdog::restarted(key);
        }
        return;
    }
    // Nothing to add about how it ended: this arrival says only that a surface's command is
    // gone, which is `Ended::unsaid` by definition.
    bridge_ended(&key, &Ended::unsaid());
}

/// Takes the shell's word that it acted on the number a view carried for this pane's bridge.
///
/// What the watch on panes nothing has dialed times its asking from, because the shell can reach
/// a view minutes after the core published it: timed from the ask, the watch replaced bridges
/// that were only slow to spawn, and asked nine times in two minutes for a pane the shell had not
/// reached once (kan a_2YBZU4Ujx). A report for an older number than the latest ask is about a
/// surface the shell is about to replace, so it starts nothing on the clock.
pub(crate) fn bridge_started(daemon: &str, pane: &str, restarts: u32) {
    let daemon = DaemonId::new(if daemon.is_empty() { LOCAL } else { daemon });
    let key = PaneKey::new(&daemon, &PaneId::new(pane));
    // Against the count the window drawing it was shown, which is that window's. A pane is in one
    // window, and only that one keeps a baseline for it.
    let latest = {
        let session = poison::lock(&SESSION, "session");
        // The holder of the pane's tab rather than the first window with a baseline: between a
        // tab moving and the next publish, the window it left still has one.
        let holder = session
            .locate(&key.pane)
            .and_then(|(_, tab)| session.window_holding(&tab))
            .filter(|window| session.windows[*window].bridge_baselines.contains_key(&key));
        match holder {
            Some(window) => session.bridge_restarts(window, &key),
            None => session.respawns.restarts(&key),
        }
    };
    let current = restarts >= latest;
    log::info(
        "bridge.started",
        fields! {
            "daemon" => daemon.to_string(),
            "pane" => pane.to_string(),
            "bridge_restarts" => restarts.to_string(),
            "latest" => latest.to_string(),
        },
    );
    if current {
        watchdog::started(&key);
    }
}

/// Panes whose bridge is known to be gone, and whose replacement has not dialed yet.
///
/// Two things watch a bridge die, and either may arrive first: the link socket this window
/// bound for the pane, which is the one that reliably does, and the renderer reporting that a
/// surface's command exited. The second arrival is not a second death.
///
/// A leaf lock: nothing is called while it is held, so it can be taken from a call site that
/// already holds `SESSION` and from one that holds nothing without an ordering to remember.
pub(super) static DARK: Mutex<BTreeSet<PaneKey>> = Mutex::new(BTreeSet::new());

/// A pane's bridge has stopped, said in its own words on the socket the app bound for it.
///
/// The arrival that actually happens. `bridge_exited` above is the renderer's, which two field
/// runs on 0.4.1 show never coming (kan a_2IRcMjFs0); this one needs no cooperation from
/// libghostty or from the dying process, because what ended is a connection this window owns.
pub(crate) fn bridge_ended(pane: &PaneKey, ended: &Ended) {
    if require_terminal(&pane.daemon, &pane.pane).is_err() {
        return;
    }
    // One death, however many things noticed it. Both watches can fire for one bridge, and
    // counting the second would spend a pane's replacements twice as fast as it earned them.
    //
    // Scoped rather than left to the temporary's lifetime, because everything below this takes
    // `SESSION` and a guard living to the end of the `if` statement would make this the one
    // place that holds `DARK` across a call - which is the whole of what the leaf-lock rule on
    // it is for.
    let news = { poison::lock(&DARK, "dark-panes").insert(pane.clone()) };
    if !news {
        return;
    }
    log::info(
        "bridge.ended",
        fields! {
            "pane" => pane.to_string(),
            "ending" => ended.ending.as_str(),
            "reason" => ended.reason.clone().unwrap_or_else(|| "(it said nothing)".into()),
            "rendered" => ended.rendered.to_string(),
        },
    );
    // The wait starts again, carrying what this bridge said: a pane that stays dark after a
    // refused attach can then say why rather than pointing at a log file.
    watchdog::ended(pane.clone(), ended.clone());
    // The mirror may not have heard yet that a pane whose bridge was let go has closed: the
    // bridge hears on its stream and the window on its control connection, in no order. A
    // bridge whose pane closed says `gone`, which is never replaced, so nothing here waits.
    replace_bridge(pane, ended.ending);
}

/// Starts another bridge for a pane whose last one ended, or says why it will not.
///
/// Nothing is spawned here. The shell owns the surfaces and a bridge is a surface's command,
/// so what this does is count the replacement and publish - and the view carrying a number the
/// shell has not seen for this pane is what makes it build one.
fn replace_bridge(pane: &PaneKey, ending: Ending) {
    let (decision, why) = {
        let mut session = poison::lock(&SESSION, "session");
        if session.quitting {
            drop(session);
            log::info(
                "bridge.replacing.skipped",
                fields! { "pane" => pane.to_string(), "why" => "the window is quitting" },
            );
            return;
        }
        let gone = if !session.holds(pane) {
            Some("the daemon no longer holds this pane")
        } else if !session.in_a_held_tab(pane) && !session.quick_terminal.owns_bridge(pane) {
            // Its tab went to another window, and letting go of the pane is what this bridge
            // ending was. Another would take the pane back from the window that has the tab
            // now.
            Some("its tab is in another window now")
        } else {
            None
        };
        match gone {
            None => (Some(session.respawns.ended(pane, clock::monotonic_now(), ending)), ""),
            Some(why) => {
                // The pane closed or left, which are the other reasons a bridge exits on its
                // own. What is left is the record of what was tried, which belongs to a pane
                // this window no longer draws.
                session.respawns.forget(pane);
                // And the wait `bridge_ended` has just started for it, with its dark-pane entry.
                // `prune` takes both back for a pane the mirror drops, but when the mirror
                // dropped this one before its bridge's ending arrived, that prune has already
                // run and will not run for this pane again - so nothing else would ever remove
                // them. Both locks are leaves, so taking them under `SESSION` is allowed.
                watchdog::closed(pane);
                poison::lock(&DARK, "dark-panes").remove(pane);
                (None, why)
            }
        }
    };

    let Some(decision) = decision else {
        log::info("bridge.replacing.skipped", fields! { "pane" => pane.to_string(), "why" => why });
        return;
    };
    match decision {
        Decision::Start(count) => {
            log::info(
                "bridge.replacing",
                fields! { "pane" => pane.to_string(), "attempt" => count.to_string() },
            );
            watchdog::ask(pane, Ask::Replacement);
            publish("bridge_replaced");
        }
        // Written down and not raised in the roster, although this is a pane nobody can type
        // into. The typeable watch already reports exactly that, and reports it here: the wait
        // restarted when the bridge exited, so five seconds after this a pane with nothing
        // dialing its socket says so on its own row. A second problem beside it would be two
        // rows about one pane, and this is the half that belongs in the log - what was tried,
        // and the one remedy nobody guesses.
        Decision::GiveUp(tried) => log::warn(
            "bridge.replacing.stopped",
            fields! {
                "pane" => pane.to_string(),
                "tried" => tried.to_string(),
                "detail" => respawn::gave_up(pane, tried),
            },
        ),
        // Not a warning. Everything worked: somebody asked for this pane in another window and
        // got it, which is the arrangement the daemon allows and the one Muster asked for on
        // their behalf. What would be wrong is taking it back, and this is that not happening.
        Decision::Yield => log::info(
            "bridge.yielded",
            fields! { "pane" => pane.to_string(), "detail" => respawn::yielded(pane) },
        ),
        // Nothing to attach to. A replacement here would be a bridge aimed at a pane the
        // daemon has just said does not exist, and its failure to dial would read as a machine
        // nobody can reach (kan a_2LMpvavhA).
        Decision::Leave => log::info(
            "bridge.replacing.skipped",
            fields! {
                "pane" => pane.to_string(),
                "why" => "the daemon says this pane's terminal no longer exists",
            },
        ),
    }
}

/// Gives a pane a bridge because somebody asked for one, and says whether there was a pane.
///
/// A person asking is not a retry, so the run of failures starts over rather than continuing.
/// Whoever ran this has usually just done something about the cause - brought the machine
/// back, or the network to it - and it is also the only way back for a pane the limit has
/// stopped rebuilding, which is what makes stopping affordable at all.
///
/// `false` is a pane no mirror in this window holds. Not an error here: the caller phrases it,
/// because the same answer reaches a person typing a name and a menu item that read one off
/// the view it was drawn from.
pub(crate) fn reattach(pane: &PaneKey) -> bool {
    let restarts = {
        let mut session = poison::lock(&SESSION, "session");
        if !session.holds(pane) {
            return false;
        }
        session.respawns.asked(pane, clock::monotonic_now())
    };
    log::info(
        "bridge.reattach.asked",
        fields! { "pane" => pane.to_string(), "restarts" => restarts.to_string() },
    );
    // Made whatever the shell has not started yet: this is the way back for a pane whose shell
    // got an ask and never started a bridge, which nothing automatic asks about again.
    watchdog::ask(pane, Ask::Person);
    publish("reattach");
    true
}

/// Asks for a bridge for a pane nothing has dialed, because nothing else is going to.
///
/// The other door into [`replace_bridge`]'s one mechanism, and the reason it exists: that one
/// runs when a bridge *ends*, and a replacement that was decided on and never started has no
/// exit to run it. Everything downstream is identical - count it and publish, and the view
/// carrying a number the shell has not seen is what makes it build the surface a bridge is the
/// command of.
///
/// Called from the watch that already knows which panes nothing is dialing, so this is told
/// when rather than deciding it. Whether asking is right at all is `respawn`'s.
pub(crate) fn bridge_stalled(pane: &PaneKey, deadline: u64) {
    let asked = {
        let mut session = poison::lock(&SESSION, "session");
        if session.quitting {
            return;
        }
        if !session.holds(pane) {
            session.respawns.forget(pane);
            return;
        }
        session.respawns.stalled(pane, clock::monotonic_now())
    };

    // `None` is a pane whose bridges are ending on their own, so the replacement policy has
    // already answered for it - it started another, or it stopped, or it left the pane to the
    // window that took it. Asking here would restart a ladder that has just stopped.
    let Some(restarts) = asked else { return };
    log::info(
        "bridge.stalled",
        fields! {
            "pane" => pane.to_string(),
            "restarts" => restarts.to_string(),
            "quiet_for_ms" => (deadline / 1_000_000).to_string(),
        },
    );
    publish("bridge_stalled");
}

/// Asks for a bridge for every pane of this daemon that nothing has dialed, now that it answers.
///
/// The moment a bridge can attach again. The bridges started while the daemon was away failed
/// to, and their failures are not new endings - the pane was already dark - so nothing else
/// asks until the watch on panes nothing has dialed, three deadlines after the drop. On a devenv
/// tunnel that came back in a second, that was fourteen seconds of dead panes on a working
/// connection, and a notification to check the machine was reachable four seconds after it was
/// (kan a_2YQD5xCFq). Every such pane also starts its wait over, so what it says if it stays
/// dark is about the bridge rather than about a connection that is back.
pub(super) fn ask_for_bridges_again(daemon: &DaemonId) {
    let unstarted = watchdog::reconnected(daemon);
    let asked: Vec<PaneKey> = {
        let mut session = poison::lock(&SESSION, "session");
        if session.quitting {
            return;
        }
        let now = clock::monotonic_now();
        let shown: Vec<PaneKey> = unstarted
            .into_iter()
            .filter(|pane| {
                session.holds(pane)
                    && (session.in_a_held_tab(pane) || session.quick_terminal.owns_bridge(pane))
            })
            .collect();
        shown.into_iter().filter(|pane| session.respawns.reconnected(pane, now).is_some()).collect()
    };
    if asked.is_empty() {
        return;
    }
    for pane in &asked {
        watchdog::ask(pane, Ask::Unprompted);
    }
    log::info(
        "bridge.reconnect.asked",
        fields! {
            "daemon" => daemon.to_string(),
            "panes" => asked.iter().map(ToString::to_string).collect::<Vec<_>>().join(","),
        },
    );
    publish("backend_reconnected");
}

/// The moment the pane becomes typeable: its bridge said `attached`, heard on the thread that
/// reads the bridge's link.
pub(super) fn typeable(daemon: &DaemonId, pane: &PaneId) {
    let key = PaneKey::new(daemon, pane);
    // Something is painting this pane again, so the next bridge to stop is news.
    poison::lock(&DARK, "dark-panes").remove(&key);
    watchdog::typeable(&key);
    ffi::emit(&Event::new(event::Payload::PaneTypeable(PaneTypeable {
        daemon_id: daemon.to_string(),
        pane_id: pane.to_string(),
    })));
}
