//! Input for a pane that holds rows (`docs/pane-types.md`, sections 9.1 and 10): what an event
//! asks of the pieces on screen, and the queue that it waits in for the type's code.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use zeno_core::input::{ChordSet, Key, KeyAction, KeyEvent, Modifiers, TEXT_EDITING};
use zeno_daemon_proto::input_event;
use zeno_lua::pane_code::{Ended, Place, Queued};
use zeno_rows::RowsInput;
use zeno_vt::{MouseAction, MouseButton};

use crate::pane_view::{Dropped, View};
use crate::pty::Grid;
use crate::rows::Drawing;
use crate::session::Reply;
use crate::writer::{Input, OwnedKey, Scroll};

/// As many inputs as wait for a type's code.
pub(crate) const MOST: usize = 1000;

/// Once the queue has been full, it takes input again when no more than these are left. The code may
/// keep as many until a list has loaded, and the next key is what ends that.
const MOST_KEPT: usize = MOST / 2;

/// What the bottom row says while input is dropped.
pub(crate) const BEHIND: &str =
    "This pane is behind. What you type is dropped until it catches up.";

/// What the header of a pane with no rows says then. What is typed goes to its program or page.
pub(crate) const TYPE_BEHIND: &str = "The type of this pane is behind. Its keys and the files you \
                                      drop are ignored until it catches up.";

/// What the bottom row says after why the type is broken, and [`restarts`] reads.
pub(crate) const RESTARTS: &str = "Enter restarts, r starts over";

/// Hears what became of a `pane send`. It may be called with the locks of the session and the view
/// held, so it only queues.
pub(crate) type Over = Box<dyn Fn(Ended) + Send + Sync>;

/// The inputs that one start of a type's code has not finished.
#[derive(Debug, Default)]
pub(crate) struct Queue {
    waiting: AtomicUsize,
    /// It was full, and takes nothing until the code has finished half of them.
    behind: AtomicBool,
}

impl Queue {
    pub(crate) fn is_behind(&self) -> bool {
        self.behind.load(Ordering::Acquire)
    }

    pub(crate) fn fall_behind(&self) {
        self.behind.store(true, Ordering::Release);
    }

    /// Whether the code has just finished enough of them, after the queue had been full.
    pub(crate) fn catches_up(&self) -> bool {
        self.waiting.load(Ordering::Acquire) <= MOST_KEPT
            && self.behind.swap(false, Ordering::AcqRel)
    }

    /// Places for `count` inputs, or for none. `emptied` is called once a queue that had been full
    /// has room again.
    pub(crate) fn places(
        self: &Arc<Self>,
        count: usize,
        emptied: impl Fn() + Send + Sync + 'static,
    ) -> Option<Vec<Place>> {
        if self.is_behind() || self.waiting.load(Ordering::Acquire) + count > MOST {
            return None;
        }
        self.waiting.fetch_add(count, Ordering::AcqRel);
        let emptied: Arc<dyn Fn() + Send + Sync> = Arc::new(emptied);
        let taken = || Taken { queue: Arc::clone(self), emptied: Arc::clone(&emptied) };
        Some((0..count).map(|_| Place::holding(taken())).collect())
    }
}

/// The inputs of one event, each at its place.
pub(crate) fn queued(
    inputs: Vec<RowsInput>,
    places: Vec<Place>,
    over: Option<Over>,
) -> Vec<Queued> {
    let queued = Queued::together(inputs, move |ended| {
        if let Some(over) = &over {
            over(ended);
        }
    });
    queued.into_iter().zip(places).map(|(input, place)| input.at(place)).collect()
}

/// What one input takes of a queue until the code has done it.
struct Taken {
    queue: Arc<Queue>,
    emptied: Arc<dyn Fn() + Send + Sync>,
}

impl Drop for Taken {
    fn drop(&mut self) {
        let were = self.queue.waiting.fetch_sub(1, Ordering::AcqRel);
        if were == MOST_KEPT + 1 && self.queue.is_behind() {
            (self.emptied)();
        }
    }
}

/// What `input` asks of the pieces that `drawing` shows on `grid`, in order. `scroll` keeps the
/// parts of a row that the wheel has turned.
pub(crate) fn asked(
    input: Input,
    drawing: &Drawing,
    grid: Grid,
    scroll: &mut Scroll,
    scroll_multiplier: f64,
) -> Vec<RowsInput> {
    let under = |position| drawing.under(cell_at(position, grid), grid);
    match input {
        Input::Key(key) => key_event(key).map(RowsInput::Key).into_iter().collect(),
        Input::Press(key) => vec![RowsInput::Key(key)],
        Input::Bound(bytes) => bound(bytes).into_iter().collect(),
        Input::Paste { text, .. } => vec![RowsInput::Paste(text)],
        Input::Send { text, keys, enter } => {
            let text = (!text.is_empty()).then_some(RowsInput::Paste(text));
            let enter = enter.then(|| KeyEvent::press(Key::Enter));
            text.into_iter().chain(keys.into_iter().chain(enter).map(RowsInput::Key)).collect()
        }
        // A click with ⌘ is the app's, for a link.
        Input::Mouse(mouse)
            if mouse.action == MouseAction::Press
                && mouse.button == Some(MouseButton::Left)
                && !mouse.modifiers.contains(Modifiers::SUPER) =>
        {
            under(mouse.position).map(RowsInput::Click).into_iter().collect()
        }
        Input::Wheel(wheel) => {
            let (_, up) = scroll.lines(&wheel, grid.cell_px(), scroll_multiplier);
            let rows = isize::try_from(-up).unwrap_or(0);
            let piece = under(wheel.position).filter(|_| rows != 0).map(|under| under.piece);
            piece.map(|piece| RowsInput::Wheel { piece, rows }).into_iter().collect()
        }
        _ => Vec::new(),
    }
}

/// The text that a chord is bound to. The app sends control codes for the chords that edit a line,
/// such as cmd+left, and those are the chords again here.
fn bound(bytes: Vec<u8>) -> Option<RowsInput> {
    let edits = TEXT_EDITING.iter().find(|(_, _, codes, _)| *codes == bytes);
    if let Some((key, modifiers, ..)) = edits {
        return Some(RowsInput::Key(KeyEvent { modifiers: *modifiers, ..KeyEvent::press(*key) }));
    }
    let text = String::from_utf8(bytes).ok()?;
    (!text.contains(char::is_control)).then_some(RowsInput::Text(text))
}

/// Whether an input is a key that starts a broken type again, and then whether it starts over. One
/// from `pane send` is not: it is meant for the type, and `r` would clear the fields it saved.
pub(crate) fn restarts(event: input_event::Input) -> Option<bool> {
    static KEYS: LazyLock<ChordSet> =
        LazyLock::new(|| ChordSet::read(["enter", "r"].map(String::from)).0);
    match crate::input::input_of(event)? {
        Input::Key(key) if key.action == KeyAction::Press => {
            key_event(key)?.bound(|key| KEYS.find(key).map(|chord| chord == "r"))
        }
        _ => None,
    }
}

/// A key that was pressed or repeats, unless it is an input method's.
fn key_event(key: OwnedKey) -> Option<KeyEvent> {
    (key.action != KeyAction::Release && !key.composing).then(|| KeyEvent {
        action: key.action,
        key: zeno_vt::key_of(key.code),
        modifiers: Modifiers(key.modifiers),
        consumed_modifiers: Modifiers(key.consumed_modifiers),
        text: key.text,
        unshifted_codepoint: char::from_u32(key.unshifted_codepoint).filter(|c| *c != '\0'),
        ..KeyEvent::default()
    })
}

#[allow(clippy::cast_possible_truncation)]
pub(crate) fn row_of(mouse: &input_event::Mouse, grid: Grid) -> u16 {
    cell_at((mouse.x as f32, mouse.y as f32), grid).0
}

/// The row and the column of a place in pixels.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn cell_at((x, y): (f32, f32), grid: Grid) -> (u16, u16) {
    let (width, height) = grid.cell_px();
    // The cast stops at the ends of a u16.
    ((f64::from(y) / height) as u16, (f64::from(x) / width) as u16)
}

/// How long a `pane send` waits to hear that the type's code has come to it.
const COMES_WITHIN: Duration = Duration::from_secs(2);

/// A `pane send` in the queue of a pane that holds rows.
#[derive(Debug)]
pub(crate) struct Sent {
    pane: String,
    ended: Receiver<Ended>,
}

/// Why a `pane send` that was queued is not known to be done.
#[derive(Debug)]
pub(crate) enum NotDone {
    /// It was not done, or not all of it.
    Refused(String),
    /// It is still in the queue.
    Queued(String),
}

/// Puts all of a `pane send` in the queue of the pane's type, or says why nothing was sent.
pub(crate) fn send(pane: &str, view: &View, send: input_event::Send) -> Result<Sent, String> {
    let (over, ended) = sync_channel(1);
    let over: Over = Box::new(move |ended| {
        let _ = over.try_send(ended);
    });
    match view.input(input_event::Input::Send(send), Some(over)) {
        Ok(()) => Ok(Sent { pane: pane.to_string(), ended }),
        Err(Dropped::NotRunning) => {
            Err(format!("the code of pane {pane}'s type does not run, so nothing was sent"))
        }
        Err(Dropped::Broken) => Err(format!(
            "pane {pane}'s type is broken, so nothing was sent. `zeno pane restart-type --pane \
             {pane}` starts it again."
        )),
        Err(Dropped::Behind) => Err(format!(
            "pane {pane} is behind, and takes no input until its type has done half of what \
             waits, so nothing was sent"
        )),
    }
}

impl Sent {
    /// Waits for the type's code to come to it, for as long as a person would.
    pub(crate) fn wait(&self) -> Result<(), NotDone> {
        let pane = &self.pane;
        match self.ended.recv_timeout(COMES_WITHIN) {
            Ok(Ended::Done) => Ok(()),
            Ok(Ended::NoText) => Err(NotDone::Refused(format!(
                "nothing in pane {pane} takes text now, so nothing was sent. `--key` presses a key \
                 there, such as `--key j` or `--key /`."
            ))),
            Ok(Ended::Undone) => Err(NotDone::Refused(format!(
                "pane {pane} undid this, because its type could not keep or show what came of it. \
                 The pane says why. Nothing that was sent after it was done."
            ))),
            Ok(Ended::Dropped) => Err(NotDone::Refused(format!(
                "this waited for a list in pane {pane} and was dropped, because the list took too \
                 long to load or something else in the pane got the keys"
            ))),
            Ok(Ended::Unread) | Err(RecvTimeoutError::Disconnected) => Err(NotDone::Refused(
                format!("the code of pane {pane}'s type was stopped before it had done this"),
            )),
            Err(RecvTimeoutError::Timeout) => Err(NotDone::Queued(format!(
                "pane {pane}'s type has not come to this within {} seconds. It is still in the \
                 pane's queue, so sending it again may do it twice.",
                COMES_WITHIN.as_secs()
            ))),
        }
    }

    pub(crate) fn reply(&self) -> Reply {
        match self.wait() {
            Ok(()) => Reply::done(),
            Err(NotDone::Refused(why)) => Reply::refused(why),
            Err(NotDone::Queued(why)) => Reply::queued(why),
        }
    }
}

#[cfg(test)]
mod tests {
    use zeno_core::input::Chord;

    use super::*;

    /// The code may keep some of them until a list has loaded, and the next key ends that.
    #[test]
    fn a_full_queue_takes_input_again_once_half_of_it_is_done() {
        let queue = Arc::new(Queue::default());
        let told = Arc::new(AtomicUsize::new(0));
        let enter = || {
            let told = Arc::clone(&told);
            queue.places(1, move || {
                told.fetch_add(1, Ordering::Relaxed);
            })
        };
        let mut sent: Vec<_> = (0..MOST).map(|_| enter().unwrap()).collect();
        assert!(enter().is_none());
        queue.fall_behind();
        sent.truncate(MOST / 2 + 1);
        assert!(!queue.catches_up() && enter().is_none());
        sent.truncate(MOST / 2);
        assert_eq!(told.load(Ordering::Relaxed), 1);
        assert!(queue.catches_up() && enter().is_some());
        drop(sent);
        assert_eq!(told.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn what_the_code_has_done_of_a_send_leaves_room_in_the_queue() {
        let queue = Arc::new(Queue::default());
        let enter = |count| queue.places(count, || ()).unwrap();
        let mut pair = enter(2);
        let mut single = enter(MOST - 2);
        queue.fall_behind();
        single.truncate(MOST / 2 - 1);
        assert!(!queue.catches_up());
        pair.remove(0);
        assert!(queue.catches_up(), "no more than half are left");
    }

    #[test]
    fn a_chord_that_edits_a_line_is_that_chord_and_not_the_code_a_shell_reads() {
        let press = Chord::parse("cmd+left").unwrap().pressed();
        let Some(RowsInput::Key(key)) = bound(vec![0x01]) else { panic!("no key") };
        assert_eq!((key.key, key.modifiers), (press.key, press.modifiers));
        assert_eq!(bound(b"text".to_vec()), Some(RowsInput::Text("text".into())));
        assert_eq!(bound(vec![0x1b, b'x']), None);
    }
}
