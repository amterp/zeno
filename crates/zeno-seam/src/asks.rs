//! What only the shell can do for somebody outside the window, since it holds the views: take a
//! picture of a canvas page or a whole window, scroll a canvas page, or give a headless window a click or a key.
//!
//! The core hands the shell a numbered ask and waits, on the asker's own thread and with no lock
//! held, for the answer carrying the same number. An answer that arrives after its asker stopped
//! waiting finds nobody and is dropped. The asker is a command-socket thread for the CLI, or a
//! thread of its own for a daemon's program, never the shell's main thread, which is the one that
//! does the work.

use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use zeno_core::canvas::CanvasScroll;
use zeno_core::composition::DaemonId;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::mirror::PaneId;

use crate::ffi;
use crate::proto::{self, Event, event};
use crate::session::patience::patience;

/// How long the shell has to answer. A picture is a single render and a click less, so a shell
/// silent this long is stuck, not busy.
const ANSWER_WAIT: Duration = Duration::from_secs(10);

const PICTURE: &str = "send a picture";

const WHAT: &str = "asks of the shell";

/// The asks of one kind the shell has not answered, by their number.
struct Asks<Answer> {
    next_asked: u64,
    pending: HashMap<u64, Sender<Result<Answer, String>>>,
}

impl<Answer> Default for Asks<Answer> {
    fn default() -> Self {
        Asks { next_asked: 0, pending: HashMap::new() }
    }
}

static CANVASES: LazyLock<Mutex<Asks<proto::CanvasScreenshot>>> = LazyLock::new(Mutex::default);
static SCROLLS: LazyLock<Mutex<Asks<proto::CanvasScrolled>>> = LazyLock::new(Mutex::default);
static WINDOWS: LazyLock<Mutex<Asks<proto::WindowScreenshot>>> = LazyLock::new(Mutex::default);
static INPUTS: LazyLock<Mutex<Asks<proto::InputGiven>>> = LazyLock::new(Mutex::default);

/// Asks the shell for a picture of the canvas `pane` on `daemon`, or of its whole page, and waits
/// for it.
pub(crate) fn take_canvas(
    daemon: &DaemonId,
    pane: &PaneId,
    full_page: bool,
) -> Result<proto::CanvasScreenshot, String> {
    let subject = format!("the window drawing canvas {pane}");
    ask(&CANVASES, &subject, PICTURE, |asked| {
        Event::new(event::Payload::TakeCanvasScreenshot(proto::TakeCanvasScreenshot {
            asked,
            daemon_id: daemon.to_string(),
            pane_id: pane.to_string(),
            full_page,
        }))
    })
}

/// Asks the shell to scroll the canvas `pane` on `daemon`, and waits to hear where it is now.
pub(crate) fn scroll_canvas(
    daemon: &DaemonId,
    pane: &PaneId,
    to: CanvasScroll,
) -> Result<proto::CanvasScrolled, String> {
    use proto::scroll_canvas_page::Target;

    let subject = format!("the window drawing canvas {pane}");
    let target = match to {
        CanvasScroll::YCssPx(y) => Target::YCssPx(y),
        CanvasScroll::Selector(selector) => Target::Selector(selector),
        CanvasScroll::Pages(pages) => Target::Pages(pages),
    };
    ask(&SCROLLS, &subject, "say where the page is", |asked| {
        Event::new(event::Payload::ScrollCanvasPage(proto::ScrollCanvasPage {
            asked,
            daemon_id: daemon.to_string(),
            pane_id: pane.to_string(),
            target: Some(target),
        }))
    })
}

/// Asks the shell for a picture of the window `name`, and waits for it.
pub(crate) fn take_window(name: &str) -> Result<proto::WindowScreenshot, String> {
    ask(&WINDOWS, name, PICTURE, |asked| {
        Event::new(event::Payload::TakeWindowScreenshot(proto::TakeWindowScreenshot { asked }))
            .for_window(name)
    })
}

/// Gives `input` to the window `name`, and waits to hear what took it.
pub(crate) fn give_input(
    name: &str,
    window_named: bool,
    input: proto::SendInput,
) -> Result<proto::InputGiven, String> {
    ask(&INPUTS, name, "say what came of the input", |asked| {
        let give = proto::GiveInput { asked, input: Some(input), window_named };
        Event::new(event::Payload::GiveInput(give)).for_window(name)
    })
}

/// `owed` is what the subject had to do, for whoever is told it did not.
fn ask<Answer>(
    asks: &Mutex<Asks<Answer>>,
    subject: &str,
    owed: &str,
    numbered: impl FnOnce(u64) -> Event,
) -> Result<Answer, String> {
    let (reply, heard) = mpsc::channel();
    let asked = {
        let mut asks = poison::lock(asks, WHAT);
        asks.next_asked += 1;
        let asked = asks.next_asked;
        asks.pending.insert(asked, reply);
        asked
    };
    ffi::emit(&numbered(asked));
    let wait = patience(ANSWER_WAIT);
    if let Ok(answer) = heard.recv_timeout(wait) {
        return answer;
    }
    // Removed first, so an answer that arrives from here on finds nobody.
    poison::lock(asks, WHAT).pending.remove(&asked);
    if let Ok(answer) = heard.try_recv() {
        return answer;
    }
    log::warn(
        "shell.unanswered",
        fields! {
            "asked_of" => subject,
            "owed" => owed,
            "wait_ms" => wait.as_millis().to_string(),
            "impact" => "whoever asked was told there was no answer",
            "check" => "whether the app's main thread is stuck",
        },
    );
    Err(format!("{subject} did not {owed} within {} ms; the window may be stuck", wait.as_millis()))
}

/// Hands the shell's picture of a canvas to whoever asked for it.
pub(crate) fn canvas_taken(answer: proto::CanvasScreenshotTaken) {
    answered(&CANVASES, answer.asked, answer.refusal, answer.screenshot, |shot| {
        zeno_core::canvas::check_screenshot(&shot.png)
    });
}

/// Tells whoever asked for a scroll what the shell says came of it.
pub(crate) fn canvas_scrolled(answer: proto::CanvasScrollAnswered) {
    answered(&SCROLLS, answer.asked, answer.refusal, answer.scrolled, |_| Ok(()));
}

/// Hands the shell's picture of a window to whoever asked for it.
pub(crate) fn window_taken(answer: proto::WindowScreenshotTaken) {
    answered(&WINDOWS, answer.asked, answer.refusal, answer.screenshot, |shot| {
        zeno_core::canvas::check_screenshot(&shot.png)
    });
}

/// Tells whoever sent input what the shell says came of it.
pub(crate) fn input_answered(answer: proto::InputAnswered) {
    answered(&INPUTS, answer.asked, answer.refusal, answer.given, |_| Ok(()));
}

fn answered<Answer>(
    asks: &Mutex<Asks<Answer>>,
    asked: u64,
    refusal: String,
    answer: Option<Answer>,
    check: impl FnOnce(&Answer) -> Result<(), String>,
) {
    let Some(reply) = poison::lock(asks, WHAT).pending.remove(&asked) else { return };
    let result = match answer {
        _ if !refusal.is_empty() => Err(refusal),
        Some(answer) => check(&answer).map(|()| answer),
        None => Err("the window answered with neither a result nor a reason".into()),
    };
    // An asker that stopped waiting has dropped its receiver.
    let _ = reply.send(result);
}
