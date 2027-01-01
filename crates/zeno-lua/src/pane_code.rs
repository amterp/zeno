//! What a daemon and the code of a pane's type tell each other (`docs/pane-types.md`, section 14).
//!
//! The daemon tells the code what happened and never waits for it. The code answers when it likes,
//! from its own thread, with what the pane should now hold.

use std::any::Any;
use std::fmt::{self, Debug};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::poison;
use zeno_core::file_ref::FileRef;
use zeno_rows::{Frame, RowsInput, Size};

use crate::host::{Json, JsonMap};

/// The code running for one pane.
pub trait Behavior: Debug + Send + Sync {
    /// Queues what happened for the code to act on. Never waits, for the code or for anything
    /// else: it is called with the session's lock held. Calls arrive in the order things happened.
    fn tell(&self, told: Told);
}

/// How the code reaches its pane. Each says false when the pane has closed, or its code was started
/// again or stopped since, and nothing was applied.
pub trait Sink: Send + Sync {
    /// Applies `update` whole.
    fn update(&self, update: Update) -> bool;

    /// Says in the pane that the code went wrong, until the code next gives rows, or in a pane that
    /// holds none until it is started again. The rows and the fields stay as they were.
    fn failed(&self, why: String) -> bool;

    /// The code is done with a key, and how long each step of it took.
    fn key_done(&self, _took: KeySteps) {}
}

/// When an input came. Two that differ only in this are the same.
#[derive(Debug, Clone, Copy)]
pub struct CameAt(Instant);

impl CameAt {
    pub fn now() -> CameAt {
        CameAt(Instant::now())
    }

    pub fn at(self) -> Instant {
        self.0
    }
}

impl PartialEq for CameAt {
    fn eq(&self, _: &CameAt) -> bool {
        true
    }
}

/// How long a key took, step by step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySteps {
    /// Before the code came to it.
    pub waiting: Duration,
    /// In what the key runs, or in the program.
    pub handler: Duration,
    /// Making the rows.
    pub draw: Duration,
    /// Giving the pane what came of it.
    pub sending: Duration,
}

impl KeySteps {
    /// The steps between moments in this order.
    pub fn between([came, started, handled, drawn, done]: [Instant; 5]) -> KeySteps {
        KeySteps {
            waiting: started.saturating_duration_since(came),
            handler: handled.saturating_duration_since(started),
            draw: drawn.saturating_duration_since(handled),
            sending: done.saturating_duration_since(drawn),
        }
    }

    pub fn total(&self) -> Duration {
        self.waiting + self.handler + self.draw + self.sending
    }
}

/// What the code of a type is told.
#[derive(Debug, Clone, PartialEq)]
pub enum Told {
    /// First, at every start: the arguments the pane was made with and the fields as last saved,
    /// which are empty in a new pane.
    Open {
        args: JsonMap,
        fields: JsonMap,
        focus: Option<String>,
        size: Option<Size>,
        on_screen: bool,
    },
    /// Whether some window shows the pane has changed.
    OnScreen(bool),
    /// The pane's grid has a new size, and its last rows are already laid out in it.
    Resized(Size),
    /// A key the type declares was pressed in the pane, or repeated. Spelled as declared, by a
    /// declaration that a reload may have replaced since.
    Key { chord: String, came: CameAt, place: Place },
    /// Files were dropped on a pane that holds no rows. In one that does they are an input.
    Drop { files: Vec<FileRef>, place: Place },
    /// What a person or a program did in a pane that holds rows, for its [`zeno_rows::Board`].
    Input(Queued),
    /// The pane has the keyboard, so its lists read again what may have changed.
    Focused,
    /// A list's source has other items to show.
    SourceChanged,
    /// A method of the type is to run, and its arguments have been checked. The code answers in
    /// an [`Answer`] with this id.
    Call { id: u64, call: Call },
    /// Somebody asked for this call to be canceled. A caller that only stops waiting for its
    /// answer does not ask. The call still needs an answer.
    CancelCall { id: u64 },
    /// Nothing the code sends from here on is used. The pane closes, or else it `restarts`: it stays,
    /// and the next code of its type has its fields. That follows at once, from the next daemon, or
    /// when the type can run again, such as after a person has repaired its file.
    Closing { restarts: bool },
}

/// What an input takes of its pane's queue. It has left the queue once the last copy is dropped,
/// which is when the code has done what it asks.
#[derive(Clone, Default)]
pub struct Place {
    _held: Option<Arc<dyn Any + Send + Sync>>,
}

impl Place {
    /// Drops `held` once the input has left the queue.
    pub fn holding(held: impl Any + Send + Sync) -> Place {
        Place { _held: Some(Arc::new(held)) }
    }
}

/// An input is the same one wherever it waits.
impl PartialEq for Place {
    fn eq(&self, _other: &Place) -> bool {
        true
    }
}

impl Debug for Place {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Place")
    }
}

/// One input in the queue of a pane that holds rows.
#[derive(Debug, Clone)]
pub struct Queued {
    input: RowsInput,
    came: CameAt,
    /// Dropped before `sent`, so that the queue has room again when the sender hears.
    _place: Place,
    sent: Arc<Sent>,
}

/// What became of the inputs that were sent together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The code came to them all.
    Done,
    /// Nothing took their text, so the ones after it were not done either.
    NoText,
    /// What one of them led to could not be kept or shown, so it was undone. The ones after it were
    /// not done, as they were meant for what it would have left.
    Undone,
    /// One of them waited for a list, and was dropped with the ones after it. The list took too long
    /// to load, or the code gave the keys to something else.
    Dropped,
    /// The code was stopped before it had done them all.
    Unread,
}

struct Sent {
    state: Mutex<SentState>,
    over: Box<dyn Fn(Ended) + Send + Sync>,
}

#[derive(Debug, Clone, Copy)]
struct SentState {
    ended: Ended,
    /// How many of them the code has still to come to.
    left: usize,
}

impl SentState {
    fn of(count: usize) -> Mutex<SentState> {
        Mutex::new(SentState { ended: Ended::Unread, left: count })
    }
}

impl Queued {
    /// The inputs of one person's key or one program's request, in order. `over` hears once what
    /// became of them, when the last has left the queue. It runs on the code's thread or wherever
    /// that one is dropped, so it holds up nothing and takes no lock.
    pub fn together(
        inputs: Vec<RowsInput>,
        over: impl Fn(Ended) + Send + Sync + 'static,
    ) -> Vec<Queued> {
        let sent = Arc::new(Sent { state: SentState::of(inputs.len()), over: Box::new(over) });
        let came = CameAt::now();
        let queued =
            |input| Queued { input, came, _place: Place::default(), sent: Arc::clone(&sent) };
        inputs.into_iter().map(queued).collect()
    }

    /// Drops `place` once this input has left the queue, whatever became of those sent with it.
    #[must_use]
    pub fn at(self, place: Place) -> Queued {
        Queued { _place: place, ..self }
    }

    /// The same input, when it came earlier than it was put in the queue.
    #[must_use]
    pub fn since(self, came: CameAt) -> Queued {
        Queued { came, ..self }
    }

    /// What to do now, which the code asks once for each. None when nothing took the text it was
    /// sent with, since a Return after a word that went nowhere would act on something else, or
    /// when one before it was dropped.
    pub fn input(&self) -> Option<&RowsInput> {
        let mut state = self.sent.state();
        if state.ended != Ended::Unread {
            return None;
        }
        state.left = state.left.saturating_sub(1);
        if state.left == 0 {
            state.ended = Ended::Done;
        }
        Some(&self.input)
    }

    /// Whether it is a key that is still to be done. Asking does not count as coming to it.
    pub fn is_key(&self) -> bool {
        let is_over =
            matches!(self.sent.state().ended, Ended::NoText | Ended::Undone | Ended::Dropped);
        !is_over && matches!(self.input, RowsInput::Key(_))
    }

    pub fn came(&self) -> CameAt {
        self.came
    }

    /// When it came, for a key or the text that an input method made of some.
    pub fn typed_at(&self) -> Option<CameAt> {
        matches!(self.input, RowsInput::Key(_) | RowsInput::Text(_)).then_some(self.came)
    }

    pub(crate) fn is_drop(&self) -> bool {
        matches!(self.input, RowsInput::Drop(_))
    }

    /// The code has come to it and has not done it yet. [`Queued::done`] says when it has.
    pub fn waits(&self) {
        let mut state = self.sent.state();
        if matches!(state.ended, Ended::Done | Ended::Unread) {
            state.ended = Ended::Unread;
            state.left += 1;
        }
    }

    /// It waited, and is done, whatever became of those sent with it.
    pub fn done(&self) {
        let _ = self.input();
    }

    /// It waited, and is not done.
    pub(crate) fn dropped(&self) {
        self.sent.state().ended = Ended::Dropped;
    }

    /// The pane is as it was before this input, and says why.
    pub fn undone(&self) {
        self.sent.state().ended = Ended::Undone;
    }

    /// Nothing in the pane took the input, and it changed nothing.
    pub fn ignored(&self) {
        if matches!(self.input, RowsInput::Text(_) | RowsInput::Paste(_)) {
            self.sent.state().ended = Ended::NoText;
        }
    }
}

impl From<RowsInput> for Queued {
    fn from(input: RowsInput) -> Queued {
        let sent = Sent { state: SentState::of(1), over: Box::new(|_| ()) };
        Queued { input, came: CameAt::now(), _place: Place::default(), sent: Arc::new(sent) }
    }
}

impl PartialEq for Queued {
    fn eq(&self, other: &Queued) -> bool {
        self.input == other.input
    }
}

impl Sent {
    fn state(&self) -> MutexGuard<'_, SentState> {
        poison::lock(&self.state, "lua.pane.queued")
    }
}

impl Drop for Sent {
    fn drop(&mut self) {
        let ended = self.state().ended;
        (self.over)(ended);
    }
}

impl Debug for Sent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Sent").field("state", &*self.state()).finish_non_exhaustive()
    }
}

/// One call of a method of a pane's type.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub method: String,
    pub args: JsonMap,
    /// The pane it was called from.
    pub caller: Option<String>,
    /// The panes whose methods led to this call, the first one first. When this method calls
    /// another pane it passes them on with its own pane added, so that panes that would call each
    /// other for ever are stopped.
    pub through: Vec<String>,
}

/// What the code answers a call with.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// The id [`Told::Call`] gave it.
    pub id: u64,
    pub end: CallEnd,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallEnd {
    /// The method returned this.
    Done(Json),
    /// The method says that nothing happened, and why.
    Refused(String),
    /// Part of what the method does may have happened, and why nobody knows.
    Unknown(String),
}

/// Something that happened in the pane, for whoever waits for it.
#[derive(Debug, Clone, PartialEq)]
pub struct Emitted {
    pub name: String,
    pub value: JsonMap,
}

/// What the code changes in its pane, all of it at once. What is left out stays as it was.
#[derive(Debug, Clone, Default)]
pub struct Update {
    /// Every field, replacing the ones there were.
    pub fields: Option<JsonMap>,
    /// The piece that has the keys now, or an empty name once none has.
    pub focus: Option<String>,
    /// Everything the pane shows. Ignored in a pane that holds no rows.
    pub frame: Option<Frame>,
    pub title: Option<String>,
    /// What happened, in order. Whoever hears of one reads the fields as this update leaves them.
    pub events: Vec<Emitted>,
    /// The calls that ended. A caller likewise reads the fields as this update leaves them.
    pub answers: Vec<Answer>,
    /// What the type tells the person, until the next key.
    pub notice: Option<String>,
    /// Which file the code has waited for a long time, or empty once it waits no more.
    pub waits_for: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn what_was_sent_with_a_text_that_nothing_took_is_not_done_either() {
        let (over, heard) = channel();
        let send = || {
            let over = over.clone();
            let inputs = [RowsInput::Paste("word".into()), RowsInput::Text("\r".into())];
            let mut sent = Queued::together(inputs.into(), move |ended| over.send(ended).unwrap());
            (sent.remove(0), sent.remove(0))
        };
        let (text, after) = send();
        assert!(text.input().is_some());
        text.ignored();
        drop(text);
        assert_eq!(after.input(), None);
        assert_eq!(heard.try_recv().ok(), None, "one is still in the queue");
        drop(after);
        assert_eq!(heard.try_recv(), Ok(Ended::NoText));

        let (text, after) = send();
        assert!(text.input().is_some() && after.input().is_some());
        drop((text, after));
        assert_eq!(heard.try_recv(), Ok(Ended::Done));

        drop(send());
        assert_eq!(heard.try_recv(), Ok(Ended::Unread));

        let (first, after) = send();
        assert!(first.input().is_some());
        drop((first, after));
        assert_eq!(heard.try_recv(), Ok(Ended::Unread), "the code stopped before the second");
    }
}
