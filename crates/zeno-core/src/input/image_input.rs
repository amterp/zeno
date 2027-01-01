use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::diagnostics::poison;
use crate::mirror::backend::PaneId;

use super::{Chord, InputEvent, InputSink, Key, KeyAction, Modifiers, NotSent};

const HELD_BYTES: usize = 64 << 10;
const HELD_EVENTS: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImagePasteError {
    Failed(String),
    Canceled,
}

impl From<String> for ImagePasteError {
    fn from(why: String) -> ImagePasteError {
        ImagePasteError::Failed(why)
    }
}

type Finished = Box<dyn FnOnce(Result<(), ImagePasteError>) + Send>;
type Stop = Box<dyn FnOnce() + Send>;
type Dispatch = Box<dyn FnOnce(&PaneId, InputEvent) -> Result<(), NotSent> + Send>;
/// Whether a pane is open now as reopened after the close given, or never reopened for `None`.
type IsOpenAs = Box<dyn Fn(&PaneId, Option<u64>) -> bool + Send + Sync>;

#[derive(Default)]
pub struct ImageCancellation {
    canceled: AtomicBool,
    stop: Mutex<Option<Stop>>,
}

impl std::fmt::Debug for ImageCancellation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageCancellation").field("canceled", &self.is_canceled()).finish()
    }
}

impl ImageCancellation {
    pub fn is_canceled(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }

    pub fn on_cancel(&self, stop: impl FnOnce() + Send + 'static) {
        let mut registered = poison::lock(&self.stop, "image cancellation");
        if self.is_canceled() {
            drop(registered);
            stop();
        } else {
            *registered = Some(Box::new(stop));
        }
    }

    fn cancel(&self) {
        self.canceled.store(true, Ordering::Release);
        let stop = poison::lock(&self.stop, "image cancellation").take();
        if let Some(stop) = stop {
            stop();
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImageUpload {
    pub id: u64,
    pub cancellation: Arc<ImageCancellation>,
}

struct Held {
    upload: ImageUpload,
    /// The pane's `reopened_after` when the upload began. A reopened pane keeps its name, and
    /// this tells the pane the upload is for from the one that took its place.
    reopened_after: Option<u64>,
    input: VecDeque<QueuedInput>,
    bytes: usize,
    finished: Finished,
}

struct QueuedInput {
    event: InputEvent,
    dispatch: Option<Dispatch>,
}

impl QueuedInput {
    fn dispatch(self, pane: &PaneId, sink: &dyn InputSink) -> Result<(), NotSent> {
        match self.dispatch {
            Some(dispatch) => dispatch(pane, self.event),
            None => sink.send(pane, self.event),
        }
    }
}

impl Held {
    fn cancel(self) {
        self.upload.cancellation.cancel();
        (self.finished)(Err(ImagePasteError::Canceled));
    }
}

#[derive(Default)]
struct State {
    next: u64,
    held: BTreeMap<PaneId, Held>,
}

impl State {
    fn take(&mut self, pane: &PaneId, id: u64) -> Option<Held> {
        self.held.get(pane).filter(|held| held.upload.id == id)?;
        self.held.remove(pane)
    }
}

pub struct ImageInput {
    sink: Arc<dyn InputSink>,
    state: Mutex<State>,
    is_open_as: IsOpenAs,
}

impl std::fmt::Debug for ImageInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageInput").field("sink", &self.sink.description()).finish_non_exhaustive()
    }
}

impl ImageInput {
    /// Input for panes that are never closed and reopened under one name.
    pub fn new(sink: Arc<dyn InputSink>) -> ImageInput {
        ImageInput::checking(sink, |_, _| true)
    }

    /// Input for panes whose names outlive them: a pane reopened in another's place keeps its
    /// name, and `is_open_as` tells which of the two is open now. Nothing held for a pane that
    /// has closed is sent, whether or not the close has been acted on: not the upload's text,
    /// and not the typing held behind it. It is asked with no lock of this one held.
    pub fn checking(
        sink: Arc<dyn InputSink>,
        is_open_as: impl Fn(&PaneId, Option<u64>) -> bool + Send + Sync + 'static,
    ) -> ImageInput {
        ImageInput { sink, state: Mutex::new(State::default()), is_open_as: Box::new(is_open_as) }
    }

    /// Begins an upload into `pane`, as it is open now: reopened after close `reopened_after`,
    /// or never reopened. An upload still held for the pane as it was before a later reopen is
    /// canceled, since the pane it was for has closed, whether or not that close was acted on.
    /// Closes are numbered upward, so one begun for an earlier opening than the held upload's is
    /// refused, as one begun before a reopen and registered after it would be.
    pub fn begin(
        &self,
        pane: &PaneId,
        reopened_after: Option<u64>,
        finished: impl FnOnce(Result<(), ImagePasteError>) + Send + 'static,
    ) -> Result<ImageUpload, String> {
        let mut state = poison::lock(&self.state, "image input");
        let replaced = match state.held.get(pane) {
            Some(held) if held.reopened_after == reopened_after => {
                return Err("an image or file is already being pasted into this pane; try again \
                            when it finishes"
                    .into());
            }
            Some(held) if held.reopened_after > reopened_after => {
                return Err("the pane was closed and reopened while this paste began".into());
            }
            Some(_) => state.held.remove(pane),
            None => None,
        };
        state.next += 1;
        let upload =
            ImageUpload { id: state.next, cancellation: Arc::new(ImageCancellation::default()) };
        state.held.insert(
            pane.clone(),
            Held {
                upload: upload.clone(),
                reopened_after,
                input: VecDeque::new(),
                bytes: 0,
                finished: Box::new(finished),
            },
        );
        drop(state);
        if let Some(replaced) = replaced {
            replaced.cancel();
        }
        Ok(upload)
    }

    /// Ends upload `id` into `pane`: pastes `result`'s text, already quoted for the pane, then
    /// sends what was typed while it ran. An upload into a pane that has closed is discarded
    /// instead, with that typing, whatever `result` is.
    pub fn finish(&self, pane: &PaneId, id: u64, result: Result<String, ImagePasteError>) -> bool {
        if self.closed(pane, id) {
            return self.discard(pane, id);
        }
        let mut state = poison::lock(&self.state, "image input");
        let Some(held) = state.take(pane, id) else { return false };
        let result = result.and_then(|text| {
            self.sink
                .send(pane, InputEvent::Paste { text, confirmed: false })
                .map_err(|why| ImagePasteError::Failed(format!("the path was not sent: {why}")))
        });
        self.release(pane, held.input);
        drop(state);
        (held.finished)(result);
        true
    }

    /// Whether upload `id`, if it is the one held for `pane`, is for a pane that has closed.
    fn closed(&self, pane: &PaneId, id: u64) -> bool {
        let held = poison::lock(&self.state, "image input")
            .held
            .get(pane)
            .filter(|held| held.upload.id == id)
            .map(|held| held.reopened_after);
        held.is_some_and(|reopened_after| !(self.is_open_as)(pane, reopened_after))
    }

    /// Whether typing for `pane` is held behind an image being pasted into it.
    pub fn holds(&self, pane: &PaneId) -> bool {
        poison::lock(&self.state, "image input").held.contains_key(pane)
    }

    #[doc(hidden)]
    pub fn queued_inputs(&self, pane: &PaneId) -> usize {
        poison::lock(&self.state, "image input").held.get(pane).map_or(0, |held| held.input.len())
    }

    /// Holds an answered send in the same order as keystrokes. `dispatch` can queue it for the
    /// daemon, but must return without waiting for its answer.
    pub fn send_answered(
        &self,
        pane: &PaneId,
        event: InputEvent,
        dispatch: impl FnOnce(&PaneId, InputEvent) -> Result<(), NotSent> + Send + 'static,
    ) -> Result<(), NotSent> {
        self.send_held(pane, QueuedInput { event, dispatch: Some(Box::new(dispatch)) })
    }

    pub fn forget(&self, pane: &PaneId) {
        let held = poison::lock(&self.state, "image input").held.remove(pane);
        if let Some(held) = held {
            held.cancel();
        }
    }

    /// Forgets `pane` if upload `id` is still the one under way there.
    pub fn discard(&self, pane: &PaneId, id: u64) -> bool {
        let held = poison::lock(&self.state, "image input").take(pane, id);
        let Some(held) = held else { return false };
        held.cancel();
        true
    }

    /// Cancels every upload into a pane that has closed, reopened in its place or not.
    pub fn forget_closed(&self) {
        // Taken before the panes are looked at, so an upload begun meanwhile, into a pane
        // reopened since, is not judged by what was open before it.
        let uploads: Vec<(PaneId, u64)> = poison::lock(&self.state, "image input")
            .held
            .iter()
            .map(|(pane, held)| (pane.clone(), held.upload.id))
            .collect();
        for (pane, id) in uploads {
            if self.closed(&pane, id) {
                self.discard(&pane, id);
            }
        }
    }

    pub fn forget_all(&self) {
        let held = std::mem::take(&mut poison::lock(&self.state, "image input").held);
        for (_, held) in held {
            held.cancel();
        }
    }

    fn release(&self, pane: &PaneId, input: VecDeque<QueuedInput>) {
        for event in input {
            let _ = event.dispatch(pane, self.sink.as_ref());
        }
    }

    fn send_held(&self, pane: &PaneId, input: QueuedInput) -> Result<(), NotSent> {
        let held =
            poison::lock(&self.state, "image input").held.get(pane).map(|held| held.upload.id);
        // Typed into the pane open now, which is not the one a closed pane's upload was for.
        if let Some(id) = held
            && self.closed(pane, id)
        {
            self.discard(pane, id);
        }
        let mut state = poison::lock(&self.state, "image input");
        let Some(held) = state.held.get_mut(pane) else {
            return input.dispatch(pane, self.sink.as_ref());
        };
        let bytes = input_bytes(&input.event);
        let interrupted = interrupts(&input.event);
        if !interrupted && held.input.len() < HELD_EVENTS && held.bytes + bytes <= HELD_BYTES {
            held.bytes += bytes;
            held.input.push_back(input);
            return Ok(());
        }
        let held = state.held.remove(pane).expect("the upload was found");
        self.release(pane, held.input);
        let sent = input.dispatch(pane, self.sink.as_ref());
        drop(state);
        held.upload.cancellation.cancel();
        let reason = if interrupted {
            ImagePasteError::Canceled
        } else {
            ImagePasteError::Failed(
                "too much input arrived while the paste was uploading; it was canceled and typing was released".into(),
            )
        };
        (held.finished)(Err(reason));
        sent
    }
}

impl InputSink for ImageInput {
    fn send(&self, pane: &PaneId, event: InputEvent) -> Result<(), NotSent> {
        if !held_input(&event) {
            return self.sink.send(pane, event);
        }
        self.send_held(pane, QueuedInput { event, dispatch: None })
    }

    fn description(&self) -> &str {
        self.sink.description()
    }
}

fn held_input(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::Key { .. }
            | InputEvent::Paste { .. }
            | InputEvent::Send { .. }
            | InputEvent::Bytes(_)
            | InputEvent::TypeKey { .. }
    )
}

fn interrupts(event: &InputEvent) -> bool {
    match event {
        InputEvent::Key { key, .. } if key.action != KeyAction::Release => {
            key.key == Key::Escape
                || (key.key == Key::KeyC
                    && key.modifiers.0 & Modifiers::CHORD.0 == Modifiers::CONTROL.0)
        }
        InputEvent::Send { keys, .. } => {
            keys.iter().filter_map(|key| Chord::parse(key).ok()).any(|chord| {
                chord.key == Key::Escape
                    || (chord.key == Key::KeyC && chord.modifiers == Modifiers::CONTROL)
            })
        }
        _ => false,
    }
}

fn input_bytes(event: &InputEvent) -> usize {
    match event {
        InputEvent::Key { key, .. } => key.text.len() + key.text_without_option.len(),
        InputEvent::Paste { text, .. } => text.len(),
        InputEvent::Send { text, keys, .. } => {
            text.len() + keys.iter().map(String::len).sum::<usize>()
        }
        InputEvent::Bytes(bytes) => bytes.len(),
        InputEvent::TypeKey { chord } => chord.len(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{KeyEvent, OptionAsAlt, Wheel};

    #[derive(Debug, Default)]
    struct Sink(Mutex<Vec<(PaneId, InputEvent)>>);

    impl InputSink for Sink {
        fn send(&self, pane: &PaneId, event: InputEvent) -> Result<(), NotSent> {
            self.0.lock().unwrap().push((pane.clone(), event));
            Ok(())
        }

        fn description(&self) -> &'static str {
            "the test's input receiver"
        }
    }

    /// Which panes are open as which reopening, where a test says; any other pane is open as
    /// whatever its upload began for.
    #[derive(Default)]
    struct Panes {
        reopened_after: BTreeMap<PaneId, Option<u64>>,
        closed: std::collections::BTreeSet<PaneId>,
    }

    struct Graph {
        input: ImageInput,
        sink: Arc<Sink>,
        finished: Arc<Mutex<Vec<Result<(), ImagePasteError>>>>,
        pane: PaneId,
        panes: Arc<Mutex<Panes>>,
    }

    impl Graph {
        fn new() -> Graph {
            let sink = Arc::new(Sink::default());
            let panes = Arc::new(Mutex::new(Panes::default()));
            let open = Arc::clone(&panes);
            Graph {
                input: ImageInput::checking(sink.clone(), move |pane, reopened_after| {
                    let panes = open.lock().unwrap();
                    !panes.closed.contains(pane)
                        && panes.reopened_after.get(pane).is_none_or(|now| *now == reopened_after)
                }),
                sink,
                finished: Arc::default(),
                pane: PaneId::new("p1"),
                panes,
            }
        }

        /// The test's pane, as reopened after close `after`.
        fn reopen(&self, after: u64) {
            self.panes.lock().unwrap().reopened_after.insert(self.pane.clone(), Some(after));
        }

        fn begin(&self) -> ImageUpload {
            self.begin_after(None).unwrap()
        }

        /// Begins an upload into the pane as reopened after close `reopened_after`.
        fn begin_after(&self, reopened_after: Option<u64>) -> Result<ImageUpload, String> {
            let finished = self.finished.clone();
            self.input.begin(&self.pane, reopened_after, move |result| {
                finished.lock().unwrap().push(result);
            })
        }

        fn send(&self, event: InputEvent) {
            self.input.send(&self.pane, event).unwrap();
        }

        fn received(&self) -> Vec<(PaneId, InputEvent)> {
            self.sink.0.lock().unwrap().clone()
        }
    }

    fn key(key: Key, modifiers: Modifiers) -> InputEvent {
        InputEvent::Key {
            key: KeyEvent { key, modifiers, action: KeyAction::Press, ..KeyEvent::default() },
            option_as_alt: OptionAsAlt::Never,
        }
    }

    #[test]
    fn a_reopened_pane_takes_a_new_upload_in_place_of_the_closed_panes() {
        let graph = Graph::new();
        let old = graph.begin_after(None).unwrap();
        graph.send(InputEvent::Bytes(b"typed before the close".to_vec()));
        assert!(graph.begin_after(None).is_err(), "two uploads ran into one pane at once");

        let new = graph.begin_after(Some(1)).unwrap();
        assert!(old.cancellation.is_canceled());
        assert!(!new.cancellation.is_canceled());
        assert!(!graph.input.finish(&graph.pane, old.id, Ok("/tmp/old.png".into())));
        assert_eq!(graph.finished.lock().unwrap().as_slice(), [Err(ImagePasteError::Canceled)]);
        assert!(graph.received().is_empty(), "the closed pane's typing reached the reopened one");

        assert!(graph.input.finish(&graph.pane, new.id, Ok("/tmp/new.png".into())));
        assert_eq!(
            graph.received(),
            [(
                graph.pane.clone(),
                InputEvent::Paste { text: "/tmp/new.png".into(), confirmed: false }
            )]
        );
    }

    #[test]
    fn a_close_acted_on_late_cancels_only_the_closed_panes_upload() {
        let graph = Graph::new();
        let other = PaneId::new("p2");
        let finished = graph.finished.clone();
        let elsewhere = graph
            .input
            .begin(&other, None, move |result| finished.lock().unwrap().push(result))
            .unwrap();
        let current = graph.begin_after(Some(4)).unwrap();

        graph.reopen(4);
        graph.panes.lock().unwrap().closed.insert(other);
        graph.input.forget_closed();
        assert!(!current.cancellation.is_canceled(), "the reopened pane's upload was canceled");
        assert!(elsewhere.cancellation.is_canceled(), "a closed pane's upload was kept");

        graph.reopen(5);
        graph.input.forget_closed();
        assert!(current.cancellation.is_canceled(), "an upload outlived its pane's reopening");
    }

    #[test]
    fn an_upload_begun_before_a_reopen_does_not_replace_one_begun_after() {
        let graph = Graph::new();
        let newer = graph.begin_after(Some(2)).unwrap();
        assert!(graph.begin_after(Some(1)).is_err());
        assert!(graph.begin_after(None).is_err());
        assert!(!newer.cancellation.is_canceled());
    }

    #[test]
    fn a_closed_panes_upload_sends_nothing_whether_it_succeeded_or_failed() {
        for result in [Ok("/tmp/old.png".to_string()), Err("conversion failed".to_string().into())]
        {
            let graph = Graph::new();
            let upload = graph.begin();
            graph.send(InputEvent::Bytes(b"draft".to_vec()));
            graph.send(key(Key::Enter, Modifiers::NONE));
            graph.reopen(1);
            assert!(graph.input.finish(&graph.pane, upload.id, result));
            assert!(graph.received().is_empty(), "the closed pane's input reached the new one");
            assert_eq!(graph.finished.lock().unwrap().as_slice(), [Err(ImagePasteError::Canceled)]);
        }
    }

    #[test]
    fn typing_into_a_reopened_pane_is_not_held_behind_the_closed_panes_upload() {
        let graph = Graph::new();
        let old = graph.begin();
        graph.send(InputEvent::Bytes(b"old draft".to_vec()));
        graph.reopen(1);
        graph.send(InputEvent::Bytes(b"new".to_vec()));
        assert!(old.cancellation.is_canceled());
        assert_eq!(graph.received(), [(graph.pane.clone(), InputEvent::Bytes(b"new".to_vec()))]);
        assert!(!graph.input.finish(&graph.pane, old.id, Ok("/tmp/old.png".into())));
    }

    #[test]
    fn the_image_precedes_held_typing_while_another_pane_keeps_receiving() {
        let graph = Graph::new();
        let upload = graph.begin();
        let typing = InputEvent::Bytes(b"explain this".to_vec());
        let enter = key(Key::Enter, Modifiers::NONE);
        let types = InputEvent::TypeKey { chord: "cmd+j".into() };
        graph.send(typing.clone());
        graph.send(types.clone());
        graph.send(enter.clone());
        let other = PaneId::new("p2");
        graph.input.send(&other, InputEvent::Bytes(b"other".to_vec())).unwrap();
        assert_eq!(graph.received(), [(other.clone(), InputEvent::Bytes(b"other".to_vec()))]);
        assert!(graph.input.finish(&graph.pane, upload.id, Ok("/tmp/image.png".into())));
        assert_eq!(
            graph.received(),
            [
                (other, InputEvent::Bytes(b"other".to_vec())),
                (
                    graph.pane.clone(),
                    InputEvent::Paste { text: "/tmp/image.png".into(), confirmed: false }
                ),
                (graph.pane.clone(), typing),
                (graph.pane.clone(), types),
                (graph.pane.clone(), enter),
            ]
        );
        assert_eq!(*graph.finished.lock().unwrap(), [Ok(())]);
        assert!(!graph.input.finish(&graph.pane, upload.id, Ok("/tmp/late.png".into())));
    }

    #[test]
    fn failure_releases_a_held_return_without_an_image() {
        let graph = Graph::new();
        let upload = graph.begin();
        let enter = key(Key::Enter, Modifiers::NONE);
        graph.send(enter.clone());
        graph.input.finish(&graph.pane, upload.id, Err("disk full".to_string().into()));
        assert_eq!(graph.received(), [(graph.pane.clone(), enter)]);
        assert_eq!(
            *graph.finished.lock().unwrap(),
            [Err(ImagePasteError::Failed("disk full".into()))]
        );
        graph.begin();
    }

    #[test]
    fn escape_and_control_c_cancel_without_waiting_for_upload_completion() {
        for cancel in [
            key(Key::Escape, Modifiers::NONE),
            key(Key::KeyC, Modifiers::CONTROL),
            InputEvent::Send { text: String::new(), keys: vec!["Escape".into()], enter: false },
            InputEvent::Send { text: String::new(), keys: vec!["ctrl+c".into()], enter: false },
        ] {
            let graph = Graph::new();
            let upload = graph.begin();
            let typing = InputEvent::Bytes(b"draft".to_vec());
            graph.send(typing.clone());
            graph.send(cancel.clone());
            assert!(upload.cancellation.is_canceled());
            assert_eq!(
                graph.received(),
                [(graph.pane.clone(), typing), (graph.pane.clone(), cancel)]
            );
            assert!(!graph.input.finish(&graph.pane, upload.id, Ok("/tmp/late.png".into())));
            assert_eq!(graph.finished.lock().unwrap().len(), 1);
            assert_eq!(*graph.finished.lock().unwrap(), [Err(ImagePasteError::Canceled)]);
        }
    }

    #[test]
    fn scrolling_is_neither_held_nor_charged_to_the_typing_budget() {
        let graph = Graph::new();
        let upload = graph.begin();
        for _ in 0..1000 {
            graph.send(InputEvent::Wheel(Wheel {
                dx: 0.0,
                dy: 1.0,
                precise: true,
                momentum: 0,
                modifiers: Modifiers::NONE,
                x: 0.0,
                y: 0.0,
            }));
        }
        assert_eq!(graph.received().len(), 1000);
        assert!(!upload.cancellation.is_canceled());
        assert!(graph.input.finish(&graph.pane, upload.id, Ok("/tmp/image.png".into())));
    }

    #[test]
    fn exceeding_either_hold_bound_cancels_the_image_without_dropping_typing() {
        let graph = Graph::new();
        let upload = graph.begin();
        let large = vec![b'x'; 65 << 10];
        graph.send(InputEvent::Bytes(large.clone()));
        assert!(upload.cancellation.is_canceled());
        assert_eq!(graph.received(), [(graph.pane.clone(), InputEvent::Bytes(large))]);

        let graph = Graph::new();
        let upload = graph.begin();
        for _ in 0..513 {
            graph.send(key(Key::KeyA, Modifiers::NONE));
        }
        assert!(upload.cancellation.is_canceled());
        assert_eq!(graph.received().len(), 513);
    }

    #[test]
    fn forgetting_a_pane_discards_its_draft_and_late_result_before_a_new_upload() {
        let graph = Graph::new();
        let old = graph.begin();
        graph.send(InputEvent::Bytes(b"old draft".to_vec()));
        assert!(graph.input.begin(&graph.pane, None, |_| {}).is_err());
        graph.input.forget(&graph.pane);
        let new = graph.begin();
        assert!(!graph.input.finish(&graph.pane, old.id, Ok("/tmp/old.png".into())));
        assert!(graph.input.finish(&graph.pane, new.id, Ok("/tmp/new.png".into())));
        assert_eq!(
            graph.received(),
            [(
                graph.pane.clone(),
                InputEvent::Paste { text: "/tmp/new.png".into(), confirmed: false }
            )]
        );
    }

    #[test]
    fn discarding_an_upload_leaves_a_newer_one_in_its_pane_alone() {
        let graph = Graph::new();
        let old = graph.begin();
        graph.send(InputEvent::Bytes(b"old draft".to_vec()));
        assert!(graph.input.discard(&graph.pane, old.id));
        assert!(old.cancellation.is_canceled());

        let new = graph.begin();
        let typing = InputEvent::Bytes(b"new draft".to_vec());
        graph.send(typing.clone());
        assert!(!graph.input.discard(&graph.pane, old.id));
        assert!(graph.input.finish(&graph.pane, new.id, Err("disk full".to_string().into())));
        assert_eq!(graph.received(), [(graph.pane.clone(), typing)]);
        assert_eq!(graph.finished.lock().unwrap()[0], Err(ImagePasteError::Canceled));
    }

    #[test]
    fn a_daemon_restart_cancels_every_held_pane_without_sending_old_drafts() {
        let graph = Graph::new();
        let first = graph.begin();
        let other = PaneId::new("p2");
        let second = graph.input.begin(&other, None, |_| {}).unwrap();
        graph.send(InputEvent::Bytes(b"old draft".to_vec()));
        graph.input.forget_all();
        assert!(first.cancellation.is_canceled());
        assert!(second.cancellation.is_canceled());
        assert!(!graph.input.finish(&graph.pane, first.id, Ok("/tmp/old.png".into())));
        assert!(graph.received().is_empty());
    }
}
