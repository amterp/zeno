//! Pictures of canvas pages, which only the shell can take: it holds the web view.
//!
//! The core hands the shell a numbered `TakeCanvasScreenshot` and waits, on the asker's own
//! thread and with no lock held, for the `CanvasScreenshotTaken` carrying the same number. An
//! answer that arrives after its asker stopped waiting finds nobody and is dropped. The asker is
//! a command-socket thread for the CLI, or a thread of its own for a daemon's program, never the
//! shell's main thread, which is the one that takes the picture.

use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::mirror::PaneId;

use crate::ffi;
use crate::proto::{self, Event, event};
use crate::session::patience::patience;

/// How long the shell has to send a picture. Taking one is a single render of the page, so a
/// shell silent this long is stuck, not busy.
const SCREENSHOT_WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Asks {
    next_asked: u64,
    pending: HashMap<u64, Sender<Result<proto::CanvasScreenshot, String>>>,
}

static ASKS: LazyLock<Mutex<Asks>> = LazyLock::new(Mutex::default);

/// Asks the shell for a picture of the canvas `pane` on `daemon`, and waits for it.
pub(crate) fn take(daemon: &DaemonId, pane: &PaneId) -> Result<proto::CanvasScreenshot, String> {
    let (reply, heard) = mpsc::channel();
    let asked = {
        let mut asks = poison::lock(&ASKS, "canvas screenshots");
        asks.next_asked += 1;
        let asked = asks.next_asked;
        asks.pending.insert(asked, reply);
        asked
    };
    ffi::emit(&Event::new(event::Payload::TakeCanvasScreenshot(proto::TakeCanvasScreenshot {
        asked,
        daemon_id: daemon.to_string(),
        pane_id: pane.to_string(),
    })));
    let wait = patience(SCREENSHOT_WAIT);
    if let Ok(answer) = heard.recv_timeout(wait) {
        return answer;
    }
    // Removed first, so an answer that arrives from here on finds nobody.
    poison::lock(&ASKS, "canvas screenshots").pending.remove(&asked);
    if let Ok(answer) = heard.try_recv() {
        return answer;
    }
    log::warn(
        "canvas_screenshot.unanswered",
        fields! {
            "daemon" => daemon.to_string(),
            "pane" => pane.to_string(),
            "wait_ms" => wait.as_millis().to_string(),
            "impact" => "the caller got no picture",
            "check" => "whether the app's main thread is stuck",
        },
    );
    Err(format!(
        "the window drawing canvas {pane} did not send a picture within {} ms; the window may \
         be stuck. Nothing was written",
        wait.as_millis()
    ))
}

/// Hands the shell's answer to whoever asked for it.
pub(crate) fn taken(answer: proto::CanvasScreenshotTaken) {
    let Some(reply) = poison::lock(&ASKS, "canvas screenshots").pending.remove(&answer.asked)
    else {
        return;
    };
    let result = match answer.screenshot {
        _ if !answer.refusal.is_empty() => Err(answer.refusal),
        Some(screenshot) => {
            zeno_core::canvas::check_screenshot(&screenshot.png).map(|()| screenshot)
        }
        None => Err("the window answered with neither a picture nor a reason".into()),
    };
    // An asker that stopped waiting has dropped its receiver.
    let _ = reply.send(result);
}
