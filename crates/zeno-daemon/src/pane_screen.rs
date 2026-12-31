//! The part of a pane that is drawn on the terminal grid, whatever draws it: libghostty's
//! terminal, its size, and the bridge that shows it on a surface.
//!
//! It knows nothing of a program. A pane that runs one holds this inside
//! [`crate::pane::PaneIo`], which adds the PTY and everything that follows from having it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as proto;

use crate::clock::{self, Moment};
use crate::persist::Persister;
use crate::pty::Grid;
use crate::screen::{Screen, Settled, Settling};
use crate::settle;
use crate::stream::{Bridge, Refusal, Written};

/// How many times this daemon has resized a pane, which orders its panes by their last resize.
static RESIZES: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub(crate) struct PaneScreen {
    pub(crate) serial: u64,
    /// The pane's lock: its terminal, and where its output stands.
    screen: Mutex<Screen>,
    /// The pane's size ([`Grid::to_bits`]), written under the pane's lock and read without it,
    /// so that nothing holding the session lock waits on a pane's.
    grid: AtomicU64,
    /// When the pane was last resized, as its place among the daemon's resizes ([`RESIZES`]).
    /// Zero for a pane still at the size it was made with.
    resized: AtomicU64,
    /// Set when the session forgets the pane, under the session's lock, before anything else of
    /// the pane is let go: after it, the pane's name may belong to another pane.
    closed: AtomicBool,
    /// Wakes whoever waits for the bridge's credit.
    flow: Flow,
    /// Told when the pane's size changes, which a restart keeps. None in tests of a lone pane.
    pub(crate) persister: Option<Arc<Persister>>,
}

/// A count of changes to a pane's bridge - attached, detached, credited, closed - that a reader
/// waiting for credit sleeps on. Its own lock, apart from the pane's, so the reader waits holding
/// neither.
#[derive(Debug, Default)]
struct Flow {
    changes: Mutex<u64>,
    changed: Condvar,
}

impl Flow {
    fn seen(&self) -> u64 {
        *poison::lock(&self.changes, "daemon.pane.flow")
    }

    fn change(&self) {
        *poison::lock(&self.changes, "daemon.pane.flow") += 1;
        self.changed.notify_all();
    }

    /// Sleeps until something changes after `seen`, or `deadline`. False at the deadline.
    fn wait(&self, seen: u64, deadline: Moment) -> bool {
        let _away = settle::away();
        let mut changes = poison::lock(&self.changes, "daemon.pane.flow");
        while *changes == seen {
            let left = deadline.saturating_duration_since(clock::now());
            if left.is_zero() {
                return false;
            }
            changes = self
                .changed
                .wait_timeout(changes, clock::nap(left))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        true
    }
}

impl PaneScreen {
    pub(crate) fn new(
        serial: u64,
        screen: Screen,
        grid: Grid,
        persister: Option<Arc<Persister>>,
    ) -> PaneScreen {
        PaneScreen {
            serial,
            screen: Mutex::new(screen),
            grid: AtomicU64::new(grid.to_bits()),
            resized: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            flow: Flow::default(),
            persister,
        }
    }

    pub(crate) fn screen(&self) -> MutexGuard<'_, Screen> {
        poison::lock(&self.screen, "daemon.pane.screen")
    }

    pub(crate) fn grid(&self) -> Grid {
        Grid::from_bits(self.grid.load(Ordering::Acquire))
    }

    /// Larger for the pane resized more recently, and zero for one never resized.
    pub(crate) fn resized(&self) -> u64 {
        self.resized.load(Ordering::Relaxed)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(crate) fn set_closed(&self) {
        self.closed.store(true, Ordering::Release);
    }

    /// Applies what the app last said to the pane's terminal, unless it has something newer.
    /// Returns what a program in the pane is to be told of it.
    pub(crate) fn settle_screen(&self, settled: &Settled) -> Option<Settling> {
        let settling = self.screen().settle(settled)?;
        if let Err(error) = &settling.scrollback {
            log::warn(
                "daemon.pane.scrollback_unchanged",
                fields! {
                    "serial" => self.serial,
                    "error" => error,
                    "impact" => "this pane keeps the history limit it had; new panes get the \
                                 new one",
                },
            );
        }
        Some(settling)
    }

    /// Waits for the pane's bridge to have room for more output, for at most `grace`, holding no
    /// lock while it waits. Returns at once with no bridge attached, or one already behind; past
    /// the grace the output goes on, and the bridge falls behind.
    ///
    /// This is what lets a burst reach a surface that keeps up whole, as Ghostty's own reader
    /// waits for its parser: the program is slowed to the bridge's pace instead of the bridge
    /// missing output. A bridge that has stopped reading holds the program only for the grace.
    pub(crate) fn wait_for_room(&self, grace: Duration) {
        let deadline = clock::now() + grace;
        loop {
            // Read before looking, so a change between the look and the sleep ends the sleep.
            let seen = self.flow.seen();
            if !self.screen().bridge_is_full() || !self.flow.wait(seen, deadline) {
                return;
            }
        }
    }

    /// Attaches a bridge to the pane. When `grid` says a size the pane does not have, `resize` is
    /// called under the pane's lock to give it that size first.
    pub(crate) fn attach_bridge(
        &self,
        bridge: Bridge,
        grid: Option<Grid>,
        takeover: bool,
        resize: impl FnOnce(&mut Screen, Grid),
    ) -> Result<(), Refusal> {
        let mut screen = self.screen();
        // Checked under the pane's lock, which the hang-up takes after setting the flag: a
        // bridge either sees the pane closed here, or is registered in time to be detached.
        if self.is_closed() {
            return Err(
                bridge.refused(proto::AttachRefusal::PaneClosed, "the pane has closed".to_string())
            );
        }
        if let Some(grid) = grid.filter(|&grid| grid != self.grid()) {
            resize(&mut screen, grid);
        }
        let attached = screen.attach(bridge, takeover);
        drop(screen);
        self.flow.change();
        attached
    }

    pub(crate) fn detach(&self, bridge: u64) {
        self.screen().detach(bridge);
        self.flow.change();
    }

    pub(crate) fn acknowledge(&self, bridge: u64, bytes: u64) {
        self.screen().acknowledge(bridge, bytes);
        self.flow.change();
    }

    /// Tells the pane's bridge why the pane is going, and lets go of it. What is returned says
    /// when the bridge has been told, for a daemon about to exit.
    pub(crate) fn close(&self, reason: proto::DetachReason) -> Option<Written> {
        let written = self.screen().close(reason);
        self.flow.change();
        written
    }

    /// Gives the pane's terminal a new size, once `tell_program` has given it to the program
    /// drawing there. `screen` is this pane's, held by the caller.
    pub(crate) fn resize_locked(
        &self,
        screen: &mut Screen,
        grid: Grid,
        tell_program: impl FnOnce() -> std::io::Result<()>,
    ) -> bool {
        let resized = tell_program()
            .map_err(|error| error.to_string())
            .and_then(|()| screen.resize(grid).map_err(|error| error.to_string()));
        match resized {
            Ok(()) => {
                self.grid.store(grid.to_bits(), Ordering::Release);
                self.resized.store(RESIZES.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
                // A size is no event, so nothing else would tell the persister. Its lock is
                // taken last by everything that takes it, so taking it under the pane's is safe.
                if let Some(persister) = &self.persister {
                    persister.changed();
                }
                true
            }
            Err(error) => {
                log::warn(
                    "daemon.pane.not_resized",
                    fields! {
                        "serial" => self.serial,
                        "error" => error,
                        "impact" => "the pane's program and its surface may disagree about its size \
                                     until the next resize",
                    },
                );
                false
            }
        }
    }
}
