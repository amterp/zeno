//! Pictures of canvas pages and of whole windows, which only the shell can take: it holds the
//! views.
//!
//! The core hands the shell a numbered ask and waits, on the asker's own thread and with no lock
//! held, for the answer carrying the same number. An answer that arrives after its asker stopped
//! waiting finds nobody and is dropped. The asker is a command-socket thread for the CLI, or a
//! thread of its own for a daemon's program, never the shell's main thread, which is the one that
//! takes the picture.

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

/// How long the shell has to send a picture. Taking one is a single render, so a shell silent
/// this long is stuck, not busy.
const SCREENSHOT_WAIT: Duration = Duration::from_secs(10);

const WHAT: &str = "screenshots";

/// The asks of one kind the shell has not answered, by their number.
struct Asks<Picture> {
    next_asked: u64,
    pending: HashMap<u64, Sender<Result<Picture, String>>>,
}

impl<Picture> Default for Asks<Picture> {
    fn default() -> Self {
        Asks { next_asked: 0, pending: HashMap::new() }
    }
}

static CANVASES: LazyLock<Mutex<Asks<proto::CanvasScreenshot>>> = LazyLock::new(Mutex::default);
static WINDOWS: LazyLock<Mutex<Asks<proto::WindowScreenshot>>> = LazyLock::new(Mutex::default);

/// Asks the shell for a picture of the canvas `pane` on `daemon`, and waits for it.
pub(crate) fn take_canvas(
    daemon: &DaemonId,
    pane: &PaneId,
) -> Result<proto::CanvasScreenshot, String> {
    let subject = format!("the window drawing canvas {pane}");
    ask(&CANVASES, &subject, |asked| {
        Event::new(event::Payload::TakeCanvasScreenshot(proto::TakeCanvasScreenshot {
            asked,
            daemon_id: daemon.to_string(),
            pane_id: pane.to_string(),
        }))
    })
}

/// Asks the shell for a picture of the window `name`, and waits for it.
pub(crate) fn take_window(name: &str) -> Result<proto::WindowScreenshot, String> {
    ask(&WINDOWS, name, |asked| {
        Event::new(event::Payload::TakeWindowScreenshot(proto::TakeWindowScreenshot { asked }))
            .for_window(name)
    })
}

fn ask<Picture>(
    asks: &Mutex<Asks<Picture>>,
    subject: &str,
    numbered: impl FnOnce(u64) -> Event,
) -> Result<Picture, String> {
    let (reply, heard) = mpsc::channel();
    let asked = {
        let mut asks = poison::lock(asks, WHAT);
        asks.next_asked += 1;
        let asked = asks.next_asked;
        asks.pending.insert(asked, reply);
        asked
    };
    ffi::emit(&numbered(asked));
    let wait = patience(SCREENSHOT_WAIT);
    if let Ok(answer) = heard.recv_timeout(wait) {
        return answer;
    }
    // Removed first, so an answer that arrives from here on finds nobody.
    poison::lock(asks, WHAT).pending.remove(&asked);
    if let Ok(answer) = heard.try_recv() {
        return answer;
    }
    log::warn(
        "screenshot.unanswered",
        fields! {
            "asked_of" => subject,
            "wait_ms" => wait.as_millis().to_string(),
            "impact" => "the caller got no picture",
            "check" => "whether the app's main thread is stuck",
        },
    );
    Err(format!(
        "{subject} did not send a picture within {} ms; the window may be stuck. Nothing was \
         written",
        wait.as_millis()
    ))
}

/// Hands the shell's picture of a canvas to whoever asked for it.
pub(crate) fn canvas_taken(answer: proto::CanvasScreenshotTaken) {
    taken(&CANVASES, answer.asked, answer.refusal, answer.screenshot, |shot| &shot.png);
}

/// Hands the shell's picture of a window to whoever asked for it.
pub(crate) fn window_taken(answer: proto::WindowScreenshotTaken) {
    taken(&WINDOWS, answer.asked, answer.refusal, answer.screenshot, |shot| &shot.png);
}

fn taken<Picture>(
    asks: &Mutex<Asks<Picture>>,
    asked: u64,
    refusal: String,
    screenshot: Option<Picture>,
    png: impl FnOnce(&Picture) -> &Vec<u8>,
) {
    let Some(reply) = poison::lock(asks, WHAT).pending.remove(&asked) else { return };
    let result = match screenshot {
        _ if !refusal.is_empty() => Err(refusal),
        Some(screenshot) => {
            zeno_core::canvas::check_screenshot(png(&screenshot)).map(|()| screenshot)
        }
        None => Err("the window answered with neither a picture nor a reason".into()),
    };
    // An asker that stopped waiting has dropped its receiver.
    let _ = reply.send(result);
}
