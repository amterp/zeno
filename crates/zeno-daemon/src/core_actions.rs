//! A program's `core.` actions, which only a window can run: the daemon hands each to one app
//! that subscribed as running them, and waits for what the window did (`docs/contracts.md`,
//! section 5.11). A program's ask for a picture of a canvas, to scroll or move its page or to
//! open a URL is handed and waited on the same way, from the same numbers.
//!
//! The wait is the API connection's own, on its own thread and with no lock held, as a plugin
//! action's wait on the plugin worker is. Each ask carries a number of its own, so two asks at
//! once are never answered with each other's ending, and an ending that comes after its asker
//! stopped waiting finds nobody and is dropped.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use prost::Message;
use zeno_daemon_proto as proto;

use crate::control::Outbox;

/// How long a program waits for a window to say what it did. A window answers as soon as its
/// own request returns, so one silent this long is stuck, not busy.
pub(crate) const CORE_ACTION_WAIT: Duration = Duration::from_secs(10);

/// The asks handed to windows and not yet ended, by their number.
#[derive(Debug, Default)]
pub(crate) struct CoreActions {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    next_asked: u64,
    pending: HashMap<u64, Pending>,
}

#[derive(Debug)]
struct Pending {
    /// The connection the ask was sent on, the only one that may end it.
    runner: u64,
    /// What it asked for, which only an answer of the same kind ends.
    wants: Wants,
    reply: Sender<Heard>,
    #[cfg(debug_assertions)]
    deadline: crate::clock::Moment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wants {
    Action,
    Screenshot,
    WindowScreenshot,
    Scroll,
    /// A URL canvas's page moved, or a URL opened.
    Window,
}

/// What an ask came to, as far as this daemon heard.
#[derive(Debug)]
pub(crate) enum Heard {
    Ran(proto::CoreActionRan),
    Screenshot(proto::CanvasScreenshotTaken),
    WindowScreenshot(proto::WindowScreenshotTaken),
    Scrolled(proto::CanvasScrolled),
    Window(proto::WindowAnswered),
    /// The app's connection closed before it said, so the action may have run.
    RunnerLeft,
    /// Nothing came within [`CORE_ACTION_WAIT`], so the action may have run.
    TimedOut,
}

/// One ask handed to a window, to wait on.
#[derive(Debug)]
pub(crate) struct Handed {
    asked: u64,
    heard: Receiver<Heard>,
    hub: Arc<CoreActions>,
}

impl CoreActions {
    #[cfg(debug_assertions)]
    pub(crate) fn expire(&self, now: crate::clock::Moment) {
        self.lock().pending.retain(|_, pending| {
            if now < pending.deadline {
                return true;
            }
            let _ = pending.reply.send(Heard::TimedOut);
            false
        });
    }

    /// Sends `ask` to `runner` under a number of its own. None when the connection is gone or
    /// too far behind to take it, in which case nothing was sent.
    pub(crate) fn hand(
        hub: &Arc<CoreActions>,
        runner: &Outbox,
        mut ask: proto::RunCoreAction,
    ) -> Option<Handed> {
        Self::send(hub, runner, Wants::Action, |asked| {
            ask.asked = asked;
            proto::control_message::Message::RunCoreAction(ask)
        })
    }

    /// Sends `ask` for a picture of a canvas to `runner`, as [`CoreActions::hand`] sends an
    /// action.
    pub(crate) fn hand_screenshot(
        hub: &Arc<CoreActions>,
        runner: &Outbox,
        mut ask: proto::TakeCanvasScreenshot,
    ) -> Option<Handed> {
        Self::send(hub, runner, Wants::Screenshot, |asked| {
            ask.asked = asked;
            proto::control_message::Message::TakeCanvasScreenshot(ask)
        })
    }

    /// Sends `ask` for a picture of a window to `runner`, as [`CoreActions::hand`] sends an
    /// action.
    pub(crate) fn hand_window_screenshot(
        hub: &Arc<CoreActions>,
        runner: &Outbox,
        mut ask: proto::TakeWindowScreenshot,
    ) -> Option<Handed> {
        Self::send(hub, runner, Wants::WindowScreenshot, |asked| {
            ask.asked = asked;
            proto::control_message::Message::TakeWindowScreenshot(ask)
        })
    }

    /// Sends `ask` to scroll a canvas's page to `runner`, as [`CoreActions::hand`] sends an action.
    pub(crate) fn hand_scroll(
        hub: &Arc<CoreActions>,
        runner: &Outbox,
        mut ask: proto::ScrollCanvas,
    ) -> Option<Handed> {
        Self::send(hub, runner, Wants::Scroll, |asked| {
            ask.asked = asked;
            proto::control_message::Message::ScrollCanvas(ask)
        })
    }

    /// Sends `ask` to move a canvas's page to `runner`, as [`CoreActions::hand`] sends an action.
    pub(crate) fn hand_navigation(
        hub: &Arc<CoreActions>,
        runner: &Outbox,
        mut ask: proto::NavigateCanvas,
    ) -> Option<Handed> {
        Self::send(hub, runner, Wants::Window, |asked| {
            ask.asked = asked;
            proto::control_message::Message::NavigateCanvas(ask)
        })
    }

    /// Sends `ask` to open a URL to `runner`, as [`CoreActions::hand`] sends an action.
    pub(crate) fn hand_url(
        hub: &Arc<CoreActions>,
        runner: &Outbox,
        mut ask: proto::OpenUrl,
    ) -> Option<Handed> {
        Self::send(hub, runner, Wants::Window, |asked| {
            ask.asked = asked;
            proto::control_message::Message::OpenUrl(ask)
        })
    }

    fn send(
        hub: &Arc<CoreActions>,
        runner: &Outbox,
        wants: Wants,
        numbered: impl FnOnce(u64) -> proto::control_message::Message,
    ) -> Option<Handed> {
        let (reply, heard) = mpsc::channel();
        let asked = {
            let mut state = hub.lock();
            state.next_asked += 1;
            let asked = state.next_asked;
            state.pending.insert(
                asked,
                Pending {
                    runner: runner.id,
                    wants,
                    reply,
                    #[cfg(debug_assertions)]
                    deadline: crate::clock::now() + CORE_ACTION_WAIT,
                },
            );
            asked
        };
        let message = proto::ControlMessage { message: Some(numbered(asked)) };
        if !runner.push(message.encode_to_vec().into()) {
            hub.lock().pending.remove(&asked);
            return None;
        }
        Some(Handed { asked, heard, hub: Arc::clone(hub) })
    }

    /// Takes what `connection` says came of an ask. Only the connection the ask was sent on may
    /// end it; an ending for an ask nobody waits on any more is dropped, as the asker has already
    /// been answered.
    pub(crate) fn ran(&self, connection: u64, ran: proto::CoreActionRan) -> Result<(), String> {
        let asked = ran.asked;
        self.end(connection, asked, Heard::Ran(ran)).map_err(|()| {
            format!(
                "core action {asked} was not sent to this connection as an action, so this one \
                 cannot say what came of it; nothing was taken"
            )
        })
    }

    /// Takes the picture `connection` sent for an ask, on the terms [`CoreActions::ran`] takes
    /// an action's ending.
    pub(crate) fn screenshot_taken(
        &self,
        connection: u64,
        taken: proto::CanvasScreenshotTaken,
    ) -> Result<(), String> {
        let asked = taken.asked;
        self.end(connection, asked, Heard::Screenshot(taken)).map_err(|()| {
            format!(
                "canvas screenshot {asked} was not asked of this connection, so this one cannot \
                 answer it; nothing was taken"
            )
        })
    }

    /// Takes the picture of a window `connection` sent for an ask, on the terms
    /// [`CoreActions::ran`] takes an action's ending.
    pub(crate) fn window_screenshot_taken(
        &self,
        connection: u64,
        taken: proto::WindowScreenshotTaken,
    ) -> Result<(), String> {
        let asked = taken.asked;
        self.end(connection, asked, Heard::WindowScreenshot(taken)).map_err(|()| {
            format!(
                "window screenshot {asked} was not asked of this connection, so this one cannot \
                 answer it; nothing was taken"
            )
        })
    }

    /// Takes what `connection` says came of a scroll, on the terms [`CoreActions::ran`] takes an
    /// action's ending.
    pub(crate) fn scrolled(
        &self,
        connection: u64,
        scrolled: proto::CanvasScrolled,
    ) -> Result<(), String> {
        let asked = scrolled.asked;
        self.end(connection, asked, Heard::Scrolled(scrolled)).map_err(|()| {
            format!(
                "canvas scroll {asked} was not asked of this connection, so this one cannot \
                 answer it; nothing was taken"
            )
        })
    }

    /// Takes what `connection` says came of a navigation or a URL, on the terms
    /// [`CoreActions::ran`] takes an action's ending.
    pub(crate) fn window_answered(
        &self,
        connection: u64,
        answered: proto::WindowAnswered,
    ) -> Result<(), String> {
        let asked = answered.asked;
        self.end(connection, asked, Heard::Window(answered)).map_err(|()| {
            format!(
                "window request {asked} was not asked of this connection, so this one cannot \
                 answer it; nothing was taken"
            )
        })
    }

    fn end(&self, connection: u64, asked: u64, heard: Heard) -> Result<(), ()> {
        let mut state = self.lock();
        let Some(pending) = state.pending.get(&asked) else { return Ok(()) };
        let answers = match &heard {
            Heard::Ran(_) => Some(Wants::Action),
            Heard::Screenshot(_) => Some(Wants::Screenshot),
            Heard::WindowScreenshot(_) => Some(Wants::WindowScreenshot),
            Heard::Scrolled(_) => Some(Wants::Scroll),
            Heard::Window(_) => Some(Wants::Window),
            Heard::RunnerLeft | Heard::TimedOut => None,
        };
        if pending.runner != connection || answers != Some(pending.wants) {
            return Err(());
        }
        let pending = state.pending.remove(&asked).expect("found above");
        // An asker that stopped waiting has dropped its receiver.
        let _ = pending.reply.send(heard);
        Ok(())
    }

    /// Ends every ask sent on `connection`, which has closed: the app may have run any of them.
    pub(crate) fn runner_left(&self, connection: u64) {
        let mut state = self.lock();
        state.pending.retain(|_, pending| {
            if pending.runner != connection {
                return true;
            }
            let _ = pending.reply.send(Heard::RunnerLeft);
            false
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Handed {
    /// Waits for what came of the ask, at most [`CORE_ACTION_WAIT`].
    pub(crate) fn wait(self) -> Heard {
        match self.receive() {
            Ok(heard) => heard,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                // Removed first, so an ending that arrives from here on finds nobody.
                self.hub.lock().pending.remove(&self.asked);
                // It may have come between the timeout and the removal.
                self.heard.try_recv().unwrap_or(Heard::TimedOut)
            }
        }
    }

    fn receive(&self) -> Result<Heard, RecvTimeoutError> {
        #[cfg(debug_assertions)]
        if crate::clock::is_held() {
            return self.heard.recv().map_err(|_| RecvTimeoutError::Disconnected);
        }
        self.heard.recv_timeout(CORE_ACTION_WAIT)
    }
}
