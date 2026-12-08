//! Keeps a window from acting on what a daemon tells it, while its record of that daemon goes on
//! changing (docs/testing.md, "A window knows a thing before it has acted on it").

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use muster::proto::{Event, event};
use muster_harness::requests::{create, in_new_tab, make};
use muster_harness::{Daemon, until};

/// A window acting on nothing one daemon tells it, until this is dropped.
pub(crate) struct HeldNotices;

#[derive(Debug)]
enum Hold {
    Off,
    AtBellIn(String),
    Held,
}

static HOLD: Mutex<Hold> = Mutex::new(Hold::Off);
static RELEASED: Condvar = Condvar::new();

fn hold() -> MutexGuard<'static, Hold> {
    HOLD.lock().unwrap_or_else(PoisonError::into_inner)
}

impl HeldNotices {
    /// Holds up the window as it marks a bell in `new_pane`, which this makes on `daemon`. The
    /// test's event callback has to hand each event to [`wait_if_held`].
    pub(crate) fn at_a_bell(daemon: &Daemon, new_pane: &str) -> HeldNotices {
        *hold() = Hold::AtBellIn(new_pane.to_string());
        let held = HeldNotices;
        make(&mut daemon.connect(), create(new_pane, in_new_tab(&new_pane.replacen('p', "t", 1))));
        daemon.type_into(new_pane, r"printf '\a'");
        until(
            "the window to stop at a bell",
            || matches!(*hold(), Hold::Held),
            || format!("{:?}", hold()),
        );
        held
    }
}

impl Drop for HeldNotices {
    fn drop(&mut self) {
        *hold() = Hold::Off;
        RELEASED.notify_all();
    }
}

/// Blocks if `event` is the one a [`HeldNotices`] holds the window at. The window calls the event
/// callback on the thread that acts on what the daemon says.
pub(crate) fn wait_if_held(event: &Event) {
    let Some(event::Payload::PaneStateChanged(pane)) = &event.payload else { return };
    let mut hold = hold();
    if !pane.rang || !matches!(&*hold, Hold::AtBellIn(chosen) if *chosen == pane.pane_id) {
        return;
    }
    *hold = Hold::Held;
    while matches!(*hold, Hold::Held) {
        hold = RELEASED.wait(hold).unwrap_or_else(PoisonError::into_inner);
    }
}
