//! A pane's type at work in one pane: its arguments, its saved fields and the code that runs for
//! it (`docs/pane-types.md`, sections 3.1 and 4).
//!
//! The daemon owns everything here except the code. The code is handed what happened
//! ([`Told`]) and answers, when it likes and from its own thread, with what the pane should now
//! hold ([`Update`]). It can therefore be slow, stuck, replaced or missing, and the pane keeps its
//! content and its fields.
//!
//! Each start of the code has a number. An update from an earlier start is dropped, so code that
//! never came back can be left behind and a new start is not disturbed by it.
//!
//! A view's lock is taken after the session's and before its pane's, and the persister's after all
//! of them. Nothing waits for the code while holding any.

use std::collections::BTreeMap;
use std::fmt::{self, Debug};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use serde_json::Value as Json;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_daemon_proto as proto;
use zeno_lua::declaration::check_message;
use zeno_rows::{Frame, Size};

use crate::effects::{Reported, Reports};
use crate::pane_history::{Happened, History, Look};
use crate::pane_screen::PaneScreen;
use crate::pane_types::TypeIdentity;
use crate::persist::{self, Persister};
use crate::pty::Grid;
use crate::rows::Drawing;
use crate::stream::{Bridge, Refusal};

pub(crate) type JsonMap = serde_json::Map<String, Json>;

/// What a type runs in each of its panes.
pub(crate) trait Code: Debug + Send + Sync {
    /// Starts the code for one pane. It is first told [`Told::Open`]. An error is shown in the
    /// pane.
    fn start(&self, pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String>;
}

/// The code running for one pane.
pub(crate) trait Behavior: Debug + Send + Sync {
    /// Queues what happened for the code to act on. Never waits, for the code or for anything
    /// else: it is called with the session's lock held. Calls arrive in the order things happened.
    fn tell(&self, told: Told);
}

/// What the code of a type is told.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Told {
    /// First, at every start: the arguments the pane was made with and the fields as last saved,
    /// which are empty in a new pane.
    Open { args: JsonMap, fields: JsonMap, focus: Option<String>, size: Option<Size> },
    /// The pane's grid has a new size, and its last rows are already laid out in it.
    Resized(Size),
    /// A key the type declares was pressed in the pane, or repeated. Spelled as declared, by a
    /// declaration that a reload may have replaced since.
    Key { chord: String },
    /// A method of the type is to run, and its arguments have been checked. The code answers in
    /// an [`Answer`] with this id.
    Call { id: u64, call: Call },
    /// Somebody asked for this call to be canceled. A caller that only stops waiting for its
    /// answer does not ask. The call still needs an answer.
    CancelCall { id: u64 },
    /// Nothing the code sends from here on is used. The pane is closing, or this daemon is handing
    /// it over.
    Closing,
}

/// One call of a method of a pane's type.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Call {
    pub(crate) method: String,
    pub(crate) args: JsonMap,
    /// The pane it was called from.
    pub(crate) caller: Option<String>,
    /// The panes whose methods led to this call, the first one first. When this method calls
    /// another pane it passes them on with its own pane added, so that panes that would call each
    /// other for ever are stopped.
    pub(crate) through: Vec<String>,
}

/// What the code answers a call with.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Answer {
    /// The id [`Told::Call`] gave it.
    pub(crate) id: u64,
    pub(crate) end: CallEnd,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CallEnd {
    /// The method returned this.
    Done(Json),
    /// The method says that nothing happened, and why.
    Refused(String),
    /// Part of what the method does may have happened, and why nobody knows.
    Unknown(String),
}

/// Takes the end of one call, and the pane's revision then. It may be called with the locks of the
/// session and the view held, so it only queues.
pub(crate) type Answered = Box<dyn FnOnce(CallEnd, String) + Send>;

/// Something that happened in the pane, for whoever waits for it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Emitted {
    pub(crate) name: String,
    pub(crate) value: JsonMap,
}

impl From<Grid> for Size {
    fn from(grid: Grid) -> Size {
        Size { cols: grid.cols, rows: grid.rows }
    }
}

/// What the code changes in its pane, all of it at once. What is left out stays as it was.
#[derive(Debug, Clone, Default)]
pub(crate) struct Update {
    /// Every field, replacing the ones there were.
    pub(crate) fields: Option<JsonMap>,
    /// The piece that has the keys.
    pub(crate) focus: Option<String>,
    /// Everything the pane shows. Ignored in a pane that holds no rows.
    pub(crate) frame: Option<Frame>,
    pub(crate) title: Option<String>,
    /// What happened, in order. Whoever hears of one reads the fields as this update leaves them.
    pub(crate) events: Vec<Emitted>,
    /// The calls that ended. A caller likewise reads the fields as this update leaves them.
    pub(crate) answers: Vec<Answer>,
    /// What the type tells the person, until the next key.
    pub(crate) notice: Option<String>,
}

/// How the code reaches its pane. It keeps neither the pane nor its view alive.
#[derive(Debug, Clone)]
pub(crate) struct ViewHandle {
    view: Weak<View>,
    run: u64,
}

impl ViewHandle {
    /// Applies `update` whole. False when the pane has closed or the code was started again or
    /// stopped since this handle was given to it, and nothing was applied.
    pub(crate) fn update(&self, update: Update) -> bool {
        self.view.upgrade().is_some_and(|view| view.update(self.run, update))
    }

    /// Says in the pane that the code went wrong, until the code next gives rows, or in a pane that
    /// holds none until it is started again. The rows and the fields stay as they were. False when
    /// [`ViewHandle::update`] would be.
    pub(crate) fn failed(&self, why: String) -> bool {
        self.view.upgrade().is_some_and(|view| view.failed(self.run, why))
    }
}

#[derive(Debug)]
pub(crate) struct View {
    pane: String,
    serial: u64,
    identity: TypeIdentity,
    args: JsonMap,
    /// The screen the rows are drawn on, for a pane that holds rows.
    screen: Option<Arc<PaneScreen>>,
    persister: Arc<Persister>,
    reports: Reports,
    /// Whether [`Held::notice`] is set, so that a key pressed while it is not takes no lock.
    has_notice: AtomicBool,
    held: Mutex<Held>,
}

#[derive(Debug)]
struct Held {
    fields: JsonMap,
    focus: Option<String>,
    history: History,
    drawing: Drawing,
    /// Why the type is broken.
    fault: Option<String>,
    /// What the type told the person. Shown over a fault, which is there again once this goes.
    notice: Option<String>,
    /// Which start of the code may update the view.
    run: u64,
    code: Option<Arc<dyn Behavior>>,
    calls: OpenCalls,
}

/// The calls the running code has not answered.
#[derive(Default)]
struct OpenCalls {
    last_id: u64,
    waiting: BTreeMap<u64, Answered>,
}

impl Debug for OpenCalls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.waiting.keys()).finish()
    }
}

/// What a view of a pane is made from.
pub(crate) struct ViewOf {
    pub(crate) pane: String,
    pub(crate) serial: u64,
    pub(crate) saved: persist::PaneType,
    pub(crate) screen: Option<Arc<PaneScreen>>,
    pub(crate) persister: Arc<Persister>,
    pub(crate) reports: Reports,
}

impl View {
    /// A view with no code running yet.
    pub(crate) fn new(of: ViewOf) -> Arc<View> {
        let persist::PaneType { identity, args, fields, focus } = of.saved;
        Arc::new(View {
            pane: of.pane,
            serial: of.serial,
            identity,
            args,
            screen: of.screen,
            persister: of.persister,
            reports: of.reports,
            has_notice: AtomicBool::new(false),
            held: Mutex::new(Held {
                fields,
                focus,
                history: History::new(),
                drawing: Drawing::default(),
                fault: None,
                notice: None,
                run: 0,
                code: None,
                calls: OpenCalls::default(),
            }),
        })
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        poison::lock(&self.held, "daemon.pane.view")
    }

    pub(crate) fn identity(&self) -> &TypeIdentity {
        &self.identity
    }

    /// What a restart, a reopen or another daemon makes this view again from.
    pub(crate) fn saved(&self) -> persist::PaneType {
        let held = self.held();
        persist::PaneType {
            identity: self.identity.clone(),
            args: self.args.clone(),
            fields: held.fields.clone(),
            focus: held.focus.clone(),
        }
    }

    /// Starts the type's code with the fields as they stand, leaving behind any that runs. When
    /// there is none to run, or it does not start, the pane says why.
    pub(crate) fn start(self: &Arc<Self>, code: Result<Option<Arc<dyn Code>>, String>) {
        self.stop();
        let run = {
            let mut held = self.held();
            // Before the code can say anything, which may be before its start returns.
            self.nothing_said(&mut held);
            held.run
        };
        let handle = ViewHandle { view: Arc::downgrade(self), run };
        let started = match code {
            Ok(None) => return self.say(&mut self.held()),
            Ok(Some(code)) => code.start(&self.pane, handle),
            Err(why) => Err(why),
        };
        let mut held = self.held();
        if held.run != run {
            // Stopped or started again while this start was still under way.
            if let Ok(code) = started {
                code.tell(Told::Closing);
            }
            return;
        }
        match started {
            Ok(code) => {
                code.tell(Told::Open {
                    args: self.args.clone(),
                    fields: held.fields.clone(),
                    focus: held.focus.clone(),
                    size: self.screen.as_ref().map(|screen| screen.grid().into()),
                });
                held.code = Some(code);
                log::info(
                    "daemon.type.started",
                    fields! { "pane" => &self.pane, "type" => &self.identity.name, "run" => run },
                );
            }
            Err(why) => {
                log::warn(
                    "daemon.type.not_started",
                    fields! {
                        "pane" => &self.pane,
                        "type" => &self.identity.name,
                        "source" => &self.identity.source,
                        "why" => &why,
                        "impact" => "the pane keeps its content and its saved fields, and its \
                                     type's code does not run",
                        "check" => "whether the plugin that provides the type is installed, turned \
                                    on and loads",
                    },
                );
                held.fault = Some(why);
                self.say(&mut held);
            }
        }
    }

    /// Shows what the view holds to say: in the bottom row of a pane that holds rows, and for any
    /// other in its header.
    fn say(&self, held: &mut Held) {
        self.has_notice.store(held.notice.is_some(), Ordering::Relaxed);
        if let Some(screen) = &self.screen {
            let said = held.said();
            held.drawing.set_notice(said);
            held.drawing.draw(screen);
        } else {
            let fault = held.notice.is_none();
            let said = held.said().map(|text| proto::TypeNotice { text, fault });
            self.reports.send(self.serial, Reported::TypeNotice(said));
        }
    }

    /// Forgets what an earlier start said. Rows stay as drawn until the code gives its first ones.
    fn nothing_said(&self, held: &mut Held) {
        (held.fault, held.notice) = (None, None);
        if self.screen.is_some() {
            self.has_notice.store(false, Ordering::Relaxed);
            held.drawing.set_notice(None);
        } else {
            self.say(held);
        }
    }

    /// Hands the code a key its type declares. False when no code runs to take it.
    pub(crate) fn key(&self, chord: String) -> bool {
        self.key_pressed();
        let held = self.held();
        if let Some(code) = &held.code {
            code.tell(Told::Key { chord });
        }
        held.code.is_some()
    }

    /// A key was pressed in the pane, whoever takes it: what the type told the person goes.
    pub(crate) fn key_pressed(&self) {
        if self.has_notice.load(Ordering::Relaxed) {
            let mut held = self.held();
            if held.notice.take().is_some() {
                self.say(&mut held);
            }
        }
    }

    /// The view's state, when the code of start `run` may still change it.
    fn held_by(&self, run: u64) -> Option<MutexGuard<'_, Held>> {
        let held = self.held();
        if held.run != run {
            log::debug(
                "daemon.type.left_behind",
                fields! { "pane" => &self.pane, "run" => run, "now" => held.run },
            );
            return None;
        }
        Some(held)
    }

    fn failed(&self, run: u64, why: String) -> bool {
        let Some(mut held) = self.held_by(run) else { return false };
        log::warn(
            "daemon.type.failed",
            fields! {
                "pane" => &self.pane,
                "type" => &self.identity.name,
                "source" => &self.identity.source,
                "run" => run,
                "why" => &why,
                "impact" => "the pane keeps the rows and the fields it had, and says why",
                "check" => "the code of the plugin that provides the type",
            },
        );
        held.fault = Some(why);
        self.say(&mut held);
        true
    }

    /// Leaves the running code behind: nothing it sends from here on is applied, whether or not
    /// it ever hears so.
    pub(crate) fn stop(&self) {
        let mut held = self.held();
        held.run += 1;
        if let Some(code) = held.code.take() {
            code.tell(Told::Closing);
        }
        let revision = held.history.revision();
        for answered in std::mem::take(&mut held.calls.waiting).into_values() {
            let why = "The code of the pane's type was stopped before the method ended.";
            answered(CallEnd::Unknown(why.to_string()), revision.clone());
        }
    }

    /// Runs a method of the type, and gives its id. `answered` gets its end, whatever becomes of
    /// the pane. An error when no code runs to be told of it, and then `answered` is dropped.
    pub(crate) fn call(&self, call: Call, answered: Answered) -> Result<u64, String> {
        let mut held = self.held();
        let Some(code) = held.code.clone() else {
            return Err(format!(
                "The code of the pane type {} is not running.",
                self.identity.name
            ));
        };
        held.calls.last_id += 1;
        let id = held.calls.last_id;
        held.calls.waiting.insert(id, answered);
        code.tell(Told::Call { id, call });
        Ok(id)
    }

    /// Asks the code to end a call early. It decides how the call ends, and one that has ended is
    /// left as it is.
    pub(crate) fn cancel_call(&self, id: u64) {
        let held = self.held();
        if let Some(code) = held.code.as_ref().filter(|_| held.calls.waiting.contains_key(&id)) {
            code.tell(Told::CancelCall { id });
        }
    }

    /// Stops the running code and forgets what it saved, so that the next start is as the pane's
    /// first was.
    pub(crate) fn forget(&self) {
        self.stop();
        let mut held = self.held();
        let before = std::mem::take(&mut held.fields);
        let revision = held.history.revision();
        held.history.fields_changed(&before, &JsonMap::new());
        held.focus = None;
        if held.history.revision() != revision {
            self.reports.send(self.serial, Reported::TypeNews);
        }
        self.persister.changed();
    }

    fn update(&self, run: u64, update: Update) -> bool {
        let Update { fields, focus, frame, title, events, answers, notice } = update;
        let Some(mut held) = self.held_by(run) else { return false };
        let revision = held.history.revision();
        let mut changed = false;
        if let Some(fields) = fields.filter(|fields| *fields != held.fields) {
            let before = std::mem::replace(&mut held.fields, fields);
            let Held { fields, history, .. } = &mut *held;
            history.fields_changed(&before, fields);
            changed = true;
        }
        if focus.is_some() && focus != held.focus {
            held.focus = focus;
            changed = true;
        }
        if let (Some(frame), Some(screen)) = (frame, &self.screen) {
            held.drawing.set_frame(frame);
            held.fault = None;
            let said = held.said();
            held.drawing.set_notice(said);
            held.drawing.draw(screen);
        }
        if notice.is_some() {
            held.notice = notice;
            self.say(&mut held);
        }
        // Under the lock, so that the titles of two updates arrive in the order they were applied.
        if let Some(title) = title {
            self.reports.send(self.serial, Reported::Title(title));
        }
        if changed {
            self.persister.changed();
        }
        for event in events {
            self.emit(&mut held, event);
        }
        if held.history.revision() != revision {
            // One that the full queue drops is made up for by the next, which tells of both.
            self.reports.send(self.serial, Reported::TypeNews);
        }
        for answer in answers {
            self.answer(&mut held, answer);
        }
        true
    }

    fn emit(&self, held: &mut Held, event: Emitted) {
        let Emitted { name, value } = &event;
        let checked = check_message(&format!("The event {name}"), &Json::Object(value.clone()));
        match checked {
            Ok(()) => held.history.emitted(event),
            Err(why) => log::warn(
                "daemon.type.event_dropped",
                fields! {
                    "pane" => &self.pane,
                    "type" => &self.identity.name,
                    "name" => name,
                    "why" => &why,
                    "impact" => "whoever waits for this event does not hear of it",
                    "check" => "the code of the plugin that provides the type",
                },
            ),
        }
    }

    /// The fields, and the revision they are at.
    pub(crate) fn fields(&self) -> (JsonMap, String) {
        let held = self.held();
        (held.fields.clone(), held.history.revision())
    }

    /// The first thing that happened after a revision, as [`History::since`] finds it. With no
    /// revision nothing has happened yet.
    pub(crate) fn look(&self, after: Option<&str>, name: Option<&str>, is_field: bool) -> Look {
        let held = self.held();
        match after {
            Some(after) => held.history.since(after, name, is_field),
            None => Look::Nothing { revision: held.history.revision() },
        }
    }

    /// What happened since this was last asked, for those who follow the pane.
    pub(crate) fn news(&self) -> Vec<Happened> {
        self.held().history.news()
    }

    fn answer(&self, held: &mut Held, Answer { id, end }: Answer) {
        let Some(answered) = held.calls.waiting.remove(&id) else {
            log::warn(
                "daemon.type.answer_unasked",
                fields! {
                    "pane" => &self.pane,
                    "type" => &self.identity.name,
                    "call" => id,
                    "impact" => "none: a call has the first answer it was given",
                    "check" => "the code that runs the type, which answered a call twice or made \
                                its id up",
                },
            );
            return;
        };
        let end = match end {
            CallEnd::Done(result) => match check_message("The method's result", &result) {
                Ok(()) => CallEnd::Done(result),
                // It ran, so nobody may take this for a call that did nothing.
                Err(why) => CallEnd::Unknown(why),
            },
            end => end,
        };
        answered(end, held.history.revision());
    }

    /// Attaches a bridge to the pane's rows, at `grid` when it says one.
    pub(crate) fn attach(
        &self,
        screen: &PaneScreen,
        bridge: Bridge,
        grid: Option<Grid>,
        takeover: bool,
    ) -> Result<(), Refusal> {
        let mut held = self.held();
        let mut resized = None;
        let attached = screen.attach_bridge(bridge, grid, takeover, |locked, grid| {
            if screen.resize_locked(locked, grid, || Ok(())) {
                held.drawing.redraw_locked(locked, grid);
                resized = Some(grid);
            }
        });
        if let Some(grid) = resized {
            held.tell_resized(grid);
        }
        attached
    }

    pub(crate) fn resize(&self, screen: &PaneScreen, grid: Grid) {
        let mut held = self.held();
        if grid == screen.grid() {
            return;
        }
        {
            let mut locked = screen.screen();
            if !screen.resize_locked(&mut locked, grid, || Ok(())) {
                return;
            }
            held.drawing.redraw_locked(&mut locked, grid);
        }
        held.tell_resized(grid);
    }
}

impl Held {
    fn said(&self) -> Option<String> {
        self.notice.clone().or_else(|| self.fault.clone())
    }

    fn tell_resized(&self, grid: Grid) {
        if let Some(code) = &self.code {
            code.tell(Told::Resized(grid.into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};

    use zeno_lua::declaration::MESSAGE_MAX_BYTES;

    use super::*;
    use crate::pane_history::What;
    use crate::screen::Screen;

    const GRID: Grid = Grid { cols: 20, rows: 2, width_px: 0, height_px: 0 };

    /// Says it failed before its start has returned.
    #[derive(Debug)]
    struct FailsAtOnce;

    #[derive(Debug)]
    struct Deaf;

    impl Code for FailsAtOnce {
        fn start(&self, _pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String> {
            assert!(view.failed("Broken at once.".into()));
            Ok(Arc::new(Deaf))
        }
    }

    impl Behavior for Deaf {
        fn tell(&self, _told: Told) {}
    }

    fn view(screen: Option<Arc<PaneScreen>>) -> Arc<View> {
        let identity = TypeIdentity { name: "test.early".into(), source: "local".into() };
        View::new(ViewOf {
            pane: "p1".into(),
            serial: 1,
            saved: persist::PaneType {
                identity,
                args: JsonMap::new(),
                fields: JsonMap::new(),
                focus: None,
            },
            screen,
            persister: Persister::new("/nonexistent/state.json".into(), true),
            reports: Reports::channel().0,
        })
    }

    /// Hands a test the handle of each start and everything its code is told.
    #[derive(Debug, Clone)]
    struct Overheard {
        started: Sender<ViewHandle>,
        told: Sender<Told>,
    }

    impl Code for Overheard {
        fn start(&self, _pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String> {
            self.started.send(view).expect("the test still listens");
            Ok(Arc::new(self.clone()))
        }
    }

    impl Behavior for Overheard {
        fn tell(&self, told: Told) {
            let _ = self.told.send(told);
        }
    }

    struct Heard {
        view: Arc<View>,
        started: Receiver<ViewHandle>,
        told: Receiver<Told>,
        ended: (Sender<CallEnd>, Receiver<CallEnd>),
    }

    impl Heard {
        fn start() -> Heard {
            let ((started, starts), (told, hears)) = (channel(), channel());
            let view = view(None);
            view.start(Ok(Some(Arc::new(Overheard { started, told }))));
            let Ok(Told::Open { .. }) = hears.try_recv() else { panic!("opened first") };
            Heard { view, started: starts, told: hears, ended: channel() }
        }

        fn call(&self) -> u64 {
            let ended = self.ended.0.clone();
            let call = Call {
                method: "show".into(),
                args: JsonMap::new(),
                caller: Some("p2".into()),
                through: vec!["p3".into()],
            };
            let answered = Box::new(move |end, _| ended.send(end).expect("the test still listens"));
            let id = self.view.call(call.clone(), answered).expect("the code runs");
            assert_eq!(self.told.try_recv(), Ok(Told::Call { id, call }));
            id
        }

        fn ends(&self) -> Vec<CallEnd> {
            self.ended.1.try_iter().collect()
        }
    }

    fn answer(id: u64, end: CallEnd) -> Update {
        Update { answers: vec![Answer { id, end }], ..Update::default() }
    }

    #[test]
    fn a_call_has_the_first_end_its_code_gives_it() {
        let heard = Heard::start();
        let code = heard.started.recv().unwrap();
        let (first, second) = (heard.call(), heard.call());
        assert_ne!(first, second);

        assert!(code.update(answer(second, CallEnd::Done(2.into()))));
        assert!(code.update(answer(second, CallEnd::Done(3.into()))));
        assert_eq!(heard.ends(), [CallEnd::Done(2.into())]);

        heard.view.cancel_call(second);
        heard.view.cancel_call(first);
        assert_eq!(heard.told.try_iter().collect::<Vec<_>>(), [Told::CancelCall { id: first }]);
        assert_eq!(heard.ends(), [], "a cancel leaves the end to the code");
        assert!(code.update(answer(first, CallEnd::Refused("Canceled.".into()))));
        assert_eq!(heard.ends(), [CallEnd::Refused("Canceled.".into())]);
    }

    #[test]
    fn what_an_update_changes_is_told_before_its_events_and_none_is_too_large() {
        let heard = Heard::start();
        let code = heard.started.recv().unwrap();
        let event = |name: &str, text: String| Emitted {
            name: name.into(),
            value: JsonMap::from_iter([("text".to_string(), text.into())]),
        };
        let update = Update {
            fields: Some(JsonMap::from_iter([("file".to_string(), "a".into())])),
            events: vec![event("large", "x".repeat(MESSAGE_MAX_BYTES)), event("small", "x".into())],
            ..Update::default()
        };
        assert!(code.update(update.clone()));
        let told = |view: &View| view.news().into_iter().map(|news| news.what).collect::<Vec<_>>();
        let small = What::Event(event("small", "x".into()));
        assert_eq!(told(&heard.view), [What::Field("file".into()), small.clone()]);
        assert!(code.update(update));
        assert_eq!(told(&heard.view), [small], "the field kept its value");
    }

    #[test]
    fn a_result_too_large_to_hand_over_leaves_its_call_unknown() {
        let heard = Heard::start();
        let id = heard.call();
        let result = Json::String("x".repeat(MESSAGE_MAX_BYTES));
        heard.started.recv().unwrap().update(answer(id, CallEnd::Done(result)));
        let [CallEnd::Unknown(why)] = &heard.ends()[..] else { panic!("one unknown end") };
        assert!(why.starts_with("The method's result is 65538 bytes"), "{why}");
    }

    #[test]
    fn a_call_open_when_its_code_stops_is_unknown() {
        let heard = Heard::start();
        let code = heard.started.recv().unwrap();
        let id = heard.call();
        heard.view.stop();
        assert!(matches!(heard.ends()[..], [CallEnd::Unknown(_)]));
        assert!(!code.update(answer(id, CallEnd::Done(1.into()))), "it was left behind");
        assert_eq!(heard.ends(), []);

        let call =
            Call { method: "show".into(), args: JsonMap::new(), caller: None, through: Vec::new() };
        let why = heard.view.call(call, Box::new(|_, _| panic!("nothing ran"))).unwrap_err();
        assert_eq!(why, "The code of the pane type test.early is not running.");
    }

    #[test]
    fn what_code_says_before_its_start_returns_stays() {
        let screen = Screen::for_tests(GRID);
        let screen = Arc::new(PaneScreen::new(1, screen, GRID, None));
        let view = view(Some(Arc::clone(&screen)));
        view.start(Ok(Some(Arc::new(FailsAtOnce))));

        // A new size draws the pane again from what the view holds.
        view.resize(&screen, Grid { cols: 30, ..GRID });
        let shown = screen.screen();
        assert_eq!(shown.rows(shown.oldest_row(), 2).lines, ["", "Broken at once."]);
    }
}
