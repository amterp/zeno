//! A pane's type at work in one pane: its arguments, its saved fields and the code that runs for
//! it (`docs/pane-types.md`, sections 3.1 and 4).
//!
//! The daemon owns everything here except the code. The code is handed what happened
//! ([`Told`]) and answers, when it likes and from another thread, with what the pane should now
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use serde_json::Value as Json;
use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::file_ref::FileRef;
use zeno_daemon_proto as proto;
use zeno_daemon_proto::input_event::{self, Input as Event};
use zeno_lua::declaration::check_message;
pub(crate) use zeno_lua::pane_code::{
    Answer, Behavior, Call, CallEnd, CameAt, Emitted, Ended, KeySteps, Place, Sink, Told, Update,
};
use zeno_lua::pane_run::TypeCode;
use zeno_rows::{ListSource, Row, RowsInput, Size};

use crate::clock;
use crate::effects::{Reported, Reports};
use crate::list_find::Searched;
use crate::pane_history::{Happened, History, Look};
use crate::pane_screen::PaneScreen;
use crate::pane_types::TypeIdentity;
use crate::persist::{self, Persister};
use crate::program_status::display_text;
use crate::pty::Grid;
use crate::rows::{Drawing, Notice, kept_to_show};
use crate::rows_input::{self, Over, Queue};
use crate::stream::{Bridge, Refusal};
use crate::writer::Scroll;

pub(crate) type JsonMap = serde_json::Map<String, Json>;

/// What a type runs in each of its panes.
pub(crate) trait Code: Debug + Send + Sync {
    /// Starts the code for one pane. It is first told [`Told::Open`]. An error is shown in the
    /// pane.
    fn start(&self, pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String>;
}

impl Code for TypeCode {
    fn start(&self, pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String> {
        Ok(Arc::new(TypeCode::start(self, pane, Arc::new(view))))
    }
}

/// Takes the end of one call, and the pane's revision then. It may be called with the locks of the
/// session and the view held, so it only queues.
pub(crate) type Answered = Box<dyn FnOnce(CallEnd, String) + Send>;

impl From<Grid> for Size {
    fn from(grid: Grid) -> Size {
        Size { cols: grid.cols, rows: grid.rows }
    }
}

/// How the code reaches its pane. It keeps neither the pane nor its view alive.
#[derive(Debug, Clone)]
pub(crate) struct ViewHandle {
    view: Weak<View>,
    run: u64,
}

impl ViewHandle {
    /// The pane, or nothing once it has closed.
    pub(crate) fn pane(&self) -> String {
        self.view.upgrade().map_or_else(String::new, |view| view.pane.clone())
    }

    /// Whether this start of the code is the pane's still. What it asked for before is not done once
    /// another has followed or the pane has closed. That happens under the session's lock, so the
    /// answer holds for as long as a caller has it.
    pub(crate) fn is_current(&self) -> bool {
        self.view.upgrade().is_some_and(|view| view.held().run == self.run)
    }

    /// Takes back what [`Sink::failed`] said. In a pane of rows, drawing does that.
    pub(crate) fn works_again(&self) {
        if let Some(view) = self.view.upgrade() {
            view.works_again(self.run);
        }
    }
}

impl Sink for ViewHandle {
    fn update(&self, update: Update) -> bool {
        self.view.upgrade().is_some_and(|view| view.update(self.run, update))
    }

    fn failed(&self, why: String) -> bool {
        self.view.upgrade().is_some_and(|view| view.failed(self.run, why))
    }

    fn key_done(&self, took: KeySteps) {
        if took.total() > SLOW_KEY
            && let Some(view) = self.view.upgrade()
        {
            view.key_was_slow(self.run, took);
        }
    }
}

/// How long a key may take from its press until the pane has what came of it.
const SLOW_KEY: Duration = Duration::from_millis(50);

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
    /// Whether the next key changes what the pane says: there is a notice to take away, or the
    /// header has not been told the latest. Any other key takes no lock.
    key_has_work: AtomicBool,
    /// How many searches of its lists began.
    finds: AtomicU64,
    held: Mutex<Held>,
}

#[derive(Debug)]
struct Held {
    fields: JsonMap,
    focus: Option<String>,
    title: String,
    history: History,
    /// The pane's grid, of a pane that is on one.
    size: Option<Size>,
    drawing: Drawing,
    /// Whether a window shows the pane.
    is_on_screen: bool,
    /// Why the type is broken, which holds until its code starts again or draws.
    fault: Option<Fault>,
    /// What the type told the person. Shown over a fault, which is there again once this goes.
    notice: Option<String>,
    /// Whether the pane is gone, and no code is to follow.
    is_closed: bool,
    /// The file that the type's code has waited for a long time, in words. Shown when there is
    /// nothing else to say, for as long as it waits.
    waits_for: Option<String>,
    /// The last run whose code started.
    started: Option<u64>,
    /// Which start of the code may update the view.
    run: u64,
    code: Option<Arc<dyn Behavior>>,
    calls: OpenCalls,
    /// The input for the type while its code is between two runs, for the next one.
    waiting: Option<Vec<Waiting>>,
    /// Whether it waits on, after the start, for what the daemon handing over still holds.
    behind_predecessor: bool,
    /// The input that the running code has not finished.
    queue: Arc<Queue>,
    scroll: Scroll,
    pressed: Option<PressedRow>,
    /// What the pane's record was last told.
    takes_text: Option<bool>,
    latest: Latest,
}

/// The row that the left button is down on, and the file it stood for.
#[derive(Debug)]
struct PressedRow {
    at: clock::Moment,
    row: u16,
    file: Option<FileRef>,
}

/// The app asks for a row's file as the button goes down. A release may never come, and the row
/// would keep a file that it has long stopped showing.
const PRESSED_ROW_LASTS: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
struct Fault {
    why: String,
    /// The type has code here, which could be started again.
    restarts: bool,
}

/// An input for the type's code: `TypeKey` for one of its keys, and in a pane that holds rows any
/// other. `over` hears what became of it, when somebody asked.
#[derive(Debug)]
struct Waiting {
    event: Event,
    came: CameAt,
    over: Option<OnOver>,
}

struct OnOver(Over);

/// Why dropped files were refused, when too much input waits.
const IS_BEHIND: &str = "the pane's type is behind, so drop them again in a moment";

/// Why an input never reaches the type's code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dropped {
    NotRunning,
    /// The type is broken, and only the keys that start it again do anything.
    Broken,
    /// More input waits than is kept.
    Behind,
}

impl Debug for OnOver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OnOver")
    }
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
    /// The identity of the daemon that runs the pane.
    pub(crate) daemon: String,
    pub(crate) is_on_screen: bool,
}

/// What [`View::call_latest`] was asked for.
#[derive(Debug, Default)]
struct Latest {
    running: Option<u64>,
    waiting: Option<Call>,
}

fn tell_latest(held: &mut Held) {
    let Some(code) = held.code.clone().filter(|_| held.latest.running.is_none()) else { return };
    let Some(call) = held.latest.waiting.take() else { return };
    held.calls.last_id += 1;
    let id = held.calls.last_id;
    held.latest.running = Some(id);
    code.tell(Told::Call { id, call });
}

fn has(lists: &[(String, Arc<dyn ListSource>)], list: &Arc<dyn ListSource>) -> bool {
    lists.iter().any(|(_, known)| Arc::ptr_eq(known, list))
}

impl View {
    /// A view with no code running yet.
    pub(crate) fn new(of: ViewOf) -> Arc<View> {
        let persist::PaneType { identity, args, fields, focus, title } = of.saved;
        let size = of.screen.as_ref().map(|screen| screen.grid().into());
        Arc::new(View {
            pane: of.pane,
            serial: of.serial,
            identity,
            args,
            screen: of.screen,
            persister: of.persister,
            reports: of.reports,
            key_has_work: AtomicBool::new(false),
            finds: AtomicU64::new(0),
            held: Mutex::new(Held {
                fields,
                focus,
                title,
                size,
                history: History::new(),
                drawing: Drawing::of_daemon(of.daemon),
                is_on_screen: of.is_on_screen,
                fault: None,
                notice: None,
                is_closed: false,
                waits_for: None,
                started: None,
                run: 0,
                code: None,
                calls: OpenCalls::default(),
                waiting: None,
                behind_predecessor: false,
                queue: Arc::default(),
                scroll: Scroll::default(),
                pressed: None,
                takes_text: None,
                latest: Latest::default(),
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
            title: held.title.clone(),
        }
    }

    /// Starts the type's code with the fields as they stand, leaving behind any that runs. When
    /// there is none to run, or it does not start, the pane says why and so does the error. To
    /// start `over`, code that starts finds the pane as it was first made.
    pub(crate) fn start(
        self: &Arc<Self>,
        code: Result<Option<Arc<dyn Code>>, String>,
        over: bool,
    ) -> Result<(), String> {
        let run = {
            let mut held = self.held();
            self.pause_held(&mut held);
            // Before the code can say anything, which may be before its start returns.
            self.nothing_said(&mut held);
            held.run
        };
        let handle = ViewHandle { view: Arc::downgrade(self), run };
        let restarts = code.is_ok();
        let started = match code {
            Ok(None) => {
                let mut held = self.held();
                held.waiting = None;
                if self.call_pane(&mut held, "") {
                    self.persister.changed();
                }
                self.say(&mut held);
                return Ok(());
            }
            Ok(Some(code)) => code.start(&self.pane, handle),
            Err(why) => Err(why),
        };
        let mut held = self.held();
        if held.run != run {
            // Stopped or started again while this start was still under way.
            if let Ok(code) = started {
                code.tell(Told::Closing { restarts: !held.is_closed });
            }
            return Err("The type was stopped or started again meanwhile.".to_string());
        }
        match started {
            Ok(code) => {
                if over {
                    self.forget(&mut held);
                }
                code.tell(Told::Open {
                    args: self.args.clone(),
                    fields: held.fields.clone(),
                    focus: held.focus.clone(),
                    size: held.size,
                    on_screen: held.is_on_screen,
                });
                held.code = Some(code);
                if !held.behind_predecessor {
                    self.tell_waiting(&mut held);
                }
                tell_latest(&mut held);
                let is_restart = held.started.replace(run).is_some();
                log::info(
                    if is_restart { "daemon.type.restarted" } else { "daemon.type.started" },
                    fields! { "pane" => &self.pane, "type" => &self.identity.name, "run" => run },
                );
                Ok(())
            }
            Err(why) => {
                log::warn(
                    "daemon.type.not_started",
                    fields! {
                        "pane" => &self.pane,
                        "plugin" => self.identity.plugin().unwrap_or_default(),
                        "type" => &self.identity.name,
                        "source" => &self.identity.source,
                        "why" => &why,
                        "impact" => "the pane keeps its content and its saved fields, and its \
                                     type's code does not run",
                        "check" => "whether the plugin that provides the type is installed, turned \
                                    on and loads",
                    },
                );
                held.waiting = None;
                self.broken(&mut held, Fault { why: why.clone(), restarts });
                Err(why)
            }
        }
    }

    /// Shows what the view holds to say: in the bottom row of a pane that holds rows, and for any
    /// other in its header.
    fn say(&self, held: &mut Held) {
        let mut told = true;
        if let Some(screen) = &self.screen {
            held.show_said(self.identity.plugin());
            held.drawing.draw(screen);
        } else {
            let fault = held.notice.is_none() && held.fault.is_some() && !held.queue.is_behind();
            let said =
                held.said(rows_input::TYPE_BEHIND).map(|text| proto::TypeNotice { text, fault });
            told = self.reports.send(self.serial, Reported::TypeNotice(said));
        }
        self.key_has_work.store(held.notice.is_some() || !told, Ordering::Relaxed);
    }

    /// Forgets what an earlier start said. Rows stay as drawn until the code gives its first ones.
    fn nothing_said(&self, held: &mut Held) {
        (held.fault, held.notice, held.waits_for) = (None, None, None);
        if self.screen.is_some() {
            self.key_has_work.store(false, Ordering::Relaxed);
            held.drawing.set_notice(None);
        } else {
            self.say(held);
        }
    }

    /// Hands the code an input, or keeps it for the start that is on its way. `over` is not called
    /// for one that is dropped.
    pub(crate) fn input(&self, event: Event, over: Option<Over>) -> Result<(), Dropped> {
        if presses(&event) {
            self.key_pressed();
        }
        let came = CameAt::now();
        let mut held = self.held();
        self.follow_button(&mut held, &event);
        if let Some(waiting) = &mut held.waiting {
            let room = waiting.len() < rows_input::MOST;
            // These are of a place on the screen, which may show something else once the code runs.
            if room && !matches!(event, Event::Wheel(_) | Event::Mouse(_)) {
                waiting.push(Waiting { event, came, over: over.map(OnOver) });
            }
            return if room { Ok(()) } else { Err(Dropped::Behind) };
        }
        self.tell_input(&mut held, event, came, over)
    }

    fn tell_input(
        &self,
        held: &mut Held,
        event: Event,
        came: CameAt,
        over: Option<Over>,
    ) -> Result<(), Dropped> {
        if held.fault.is_some() && self.screen.is_some() {
            return self.broken_input(held, event);
        }
        let Some(code) = held.code.clone() else { return Err(Dropped::NotRunning) };
        let (event, screen) = match (event, &self.screen) {
            (Event::TypeKey(key), _) => {
                let place = self.place(held)?;
                code.tell(Told::Key { chord: key.chord, came, place });
                return Ok(());
            }
            (Event::Focus(focus), Some(_)) => {
                if focus.focused {
                    code.tell(Told::Focused);
                }
                return Ok(());
            }
            (event, Some(screen)) => (event, screen),
            // A program's input goes to its writer.
            (_, None) => return Ok(()),
        };
        let Some(input) = crate::input::input_of(event) else { return Ok(()) };
        let multiplier = screen.screen().scroll_multiplier();
        let Held { drawing, scroll, .. } = &mut *held;
        let asked = rows_input::asked(input, drawing, screen.grid(), scroll, multiplier);
        if asked.is_empty() {
            if let Some(over) = over {
                over(Ended::Done);
            }
            return Ok(());
        }
        self.enter(held, &*code, asked, came, over)
    }

    /// Hands the code what an input asks of its pieces, or nothing while too much waits.
    fn enter(
        &self,
        held: &mut Held,
        code: &dyn Behavior,
        asked: Vec<RowsInput>,
        came: CameAt,
        over: Option<Over>,
    ) -> Result<(), Dropped> {
        let places = self.places(held, asked.len())?;
        for queued in rows_input::queued(asked, places, over) {
            code.tell(Told::Input(queued.since(came)));
        }
        Ok(())
    }

    /// A place for one input.
    fn place(&self, held: &mut Held) -> Result<Place, Dropped> {
        Ok(self.places(held, 1)?.pop().unwrap_or_default())
    }

    /// Places for `count` inputs in the queue of the code, which the pane says when it is full.
    fn places(&self, held: &mut Held, count: usize) -> Result<Vec<Place>, Dropped> {
        if held.queue.catches_up() {
            self.say(held);
        }
        let (reports, serial) = (self.reports.clone(), self.serial);
        let emptied = move || {
            reports.send(serial, Reported::TypeCaughtUp);
        };
        let Some(places) = held.queue.places(count, emptied) else {
            if !held.queue.is_behind() {
                held.queue.fall_behind();
                log::warn(
                    "daemon.type.input_dropped",
                    fields! {
                        "pane" => &self.pane,
                        "type" => &self.identity.name,
                        "impact" => "input for the pane is dropped until its type's code has done \
                                     what waits",
                        "check" => "what the code of the type does that takes so long",
                    },
                );
                // The code may have done the last of them just before.
                held.queue.catches_up();
                self.say(held);
            }
            return Err(Dropped::Behind);
        };
        Ok(places)
    }

    /// The keys that a pane of rows takes while its type is broken: Return starts the type again,
    /// and `r` starts it over.
    fn broken_input(&self, held: &Held, event: Event) -> Result<(), Dropped> {
        let start_over = match (event, &held.fault) {
            (Event::Focus(_), _) => return Ok(()),
            (event, Some(Fault { restarts: true, .. })) => rows_input::restarts(event),
            _ => None,
        };
        let start_over = start_over.ok_or(Dropped::Broken)?;
        let sent = self.reports.send(self.serial, Reported::RestartType { start_over });
        if sent { Ok(()) } else { Err(Dropped::Behind) }
    }

    /// The file that the whole of a row stands for, at a row counted from 0. Just after a press on
    /// that row it is the file that was pressed, since the click may have moved the rows.
    pub(crate) fn file_at(&self, row: u16) -> Option<FileRef> {
        let held = self.held();
        match &held.pressed {
            Some(pressed) if pressed.row == row && clock::since(pressed.at) < PRESSED_ROW_LASTS => {
                pressed.file.clone()
            }
            _ => held.drawing.file_of(row, self.screen.as_ref()?.grid()),
        }
    }

    fn follow_button(&self, held: &mut Held, event: &Event) {
        let (Event::Mouse(mouse), Some(screen)) = (event, &self.screen) else { return };
        if mouse.button() != proto::MouseButton::Left {
            return;
        }
        match mouse.action() {
            proto::MouseAction::Press => {
                let row = rows_input::row_of(mouse, screen.grid());
                let file = held.drawing.file_of(row, screen.grid());
                held.pressed = Some(PressedRow { at: clock::now(), row, file });
            }
            proto::MouseAction::Release => held.pressed = None,
            _ => {}
        }
    }

    /// Hands the code files that were dropped on the pane, and in one that holds rows what is at
    /// the cell `at`. They do not wait for code that is still to start: the person is there to drop
    /// them again, and may think by then that nothing came of it.
    pub(crate) fn drop_files(
        &self,
        files: Vec<FileRef>,
        at: Option<(u16, u16)>,
    ) -> Result<(), String> {
        let mut held = self.held();
        if held.fault.is_some() {
            return Err("the pane's type is broken, and takes files once it is restarted".into());
        }
        let running = held.code.clone().filter(|_| held.waiting.is_none());
        let code = running.ok_or("the pane's type is not running yet, so drop them again")?;
        let Some(screen) = &self.screen else {
            self.forget_notice(&mut held);
            let place = self.place(&mut held).map_err(|_| IS_BEHIND)?;
            code.tell(Told::Drop { files, place });
            return Ok(());
        };
        // Found while the notice is there, since nothing behind it was dropped on.
        let dropped = held
            .drawing
            .dropped(files, at, screen.grid())
            .ok_or("the list has changed under the pointer, so drop them again")?;
        self.forget_notice(&mut held);
        self.enter(&mut held, &*code, vec![RowsInput::Drop(dropped)], CameAt::now(), None)
            .map_err(|_| IS_BEHIND.into())
    }

    /// Takes away what the pane says of dropped input, once the code has done all that waited.
    pub(crate) fn caught_up(&self) {
        let mut held = self.held();
        if held.queue.catches_up() {
            self.say(&mut held);
        }
    }

    /// Gives up the input that waits, for the daemon that has taken over, and takes no more. One
    /// that somebody waits to hear of is dropped, which tells them that nothing was done.
    pub(crate) fn take_waiting(&self) -> Vec<proto::InputEvent> {
        let mut held = self.held();
        // Else Return would start the code again here.
        held.fault = None;
        let waiting = held.waiting.take().unwrap_or_default();
        drop(held);
        let unheard = waiting.into_iter().filter(|waiting| waiting.over.is_none());
        let event = |Waiting { event, .. }| proto::InputEvent {
            input: Some(event),
            ..proto::InputEvent::default()
        };
        unheard.map(event).collect()
    }

    /// Has the type's input wait, also once its code runs, until [`View::follow_predecessor`].
    pub(crate) fn wait_for_predecessor(&self) {
        let mut held = self.held();
        held.behind_predecessor = true;
        held.waiting.get_or_insert_default();
    }

    /// Tells the code `earlier`, the input that the daemon handing over held to the end, and then
    /// what has waited here since.
    pub(crate) fn follow_predecessor(&self, earlier: Vec<proto::InputEvent>) {
        let mut held = self.held();
        if !std::mem::take(&mut held.behind_predecessor) {
            return;
        }
        if let Some(waiting) = &mut held.waiting {
            let earlier = earlier.into_iter().filter_map(|event| event.input);
            // What the other daemon kept does not say when it came.
            let came = CameAt::now();
            let earlier = earlier.map(|event| Waiting { event, came, over: None });
            waiting.splice(..0, earlier);
            if held.code.is_some() {
                self.tell_waiting(&mut held);
            }
        }
    }

    fn tell_waiting(&self, held: &mut Held) {
        for Waiting { event, came, over } in held.waiting.take().into_iter().flatten() {
            let _ = self.tell_input(held, event, came, over.map(|OnOver(over)| over));
        }
    }

    /// A key was pressed in the pane, whoever takes it: what the type told the person goes.
    pub(crate) fn key_pressed(&self) {
        if self.key_has_work.load(Ordering::Relaxed) {
            self.forget_notice(&mut self.held());
        }
    }

    fn forget_notice(&self, held: &mut Held) {
        held.notice = None;
        self.say(held);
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
                "plugin" => self.identity.plugin().unwrap_or_default(),
                "type" => &self.identity.name,
                "source" => &self.identity.source,
                "run" => run,
                "why" => &why,
                "impact" => "the pane keeps the rows and the fields it had, and says why",
                "check" => "the code of the plugin that provides the type",
            },
        );
        self.broken(&mut held, Fault { why, restarts: true });
        true
    }

    /// A fault newer than what the type last told the person is what they are shown.
    fn broken(&self, held: &mut Held, fault: Fault) {
        held.fault = Some(Fault { why: kept_to_show(fault.why), ..fault });
        held.notice = None;
        self.say(held);
        self.tell_takes_text(held);
    }

    /// Has the pane's record say whether something in the pane takes text.
    fn tell_takes_text(&self, held: &mut Held) {
        let takes_text = held.drawing.takes_text() && held.fault.is_none();
        if self.screen.is_some()
            && held.takes_text != Some(takes_text)
            && self.reports.send(self.serial, Reported::TakesText(takes_text))
        {
            held.takes_text = Some(takes_text);
        }
    }

    /// The pane closes. This leaves the running code behind: nothing it sends from here on is
    /// applied, whether or not it ever hears so.
    pub(crate) fn close(&self) {
        let mut held = self.held();
        held.is_closed = true;
        self.stop(&mut held);
    }

    /// Stops the running code, as [`View::close`] does, for a start that is to follow. The type's
    /// keys wait for it.
    pub(crate) fn pause(&self) {
        self.pause_held(&mut self.held());
    }

    /// Pauses only code that runs: nothing is sure to start what is stopped or did not start.
    pub(crate) fn pause_running(&self) {
        let mut held = self.held();
        if held.code.is_some() {
            self.pause_held(&mut held);
        }
    }

    fn pause_held(&self, held: &mut Held) {
        self.stop(held);
        held.waiting.get_or_insert_default();
    }

    fn stop(&self, held: &mut Held) {
        if let Some(code) = held.code.take() {
            log::info(
                "daemon.type.stopped",
                fields! {
                    "pane" => &self.pane,
                    "type" => &self.identity.name,
                    "run" => held.run,
                    "pane_closed" => held.is_closed,
                },
            );
            code.tell(Told::Closing { restarts: !held.is_closed });
        }
        held.run += 1;
        held.latest.running = None;
        held.queue = Arc::default();
        let revision = held.history.revision();
        for answered in std::mem::take(&mut held.calls.waiting).into_values() {
            let why = "The code of the pane's type was stopped before the method ended.";
            answered(CallEnd::Unknown(why.to_string()), revision.clone());
        }
    }

    /// Whether the type's keys wait for code that has still to start.
    pub(crate) fn is_paused(&self) -> bool {
        let held = self.held();
        held.code.is_none() && held.waiting.is_some()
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

    /// Runs a method of the type for whoever follows with this pane and wants no answer. One runs at
    /// a time. While it does, or while no code runs, the newest call waits and replaces the one that
    /// did.
    pub(crate) fn call_latest(&self, call: Call) {
        let mut held = self.held();
        held.latest.waiting = Some(call);
        tell_latest(&mut held);
    }

    /// Asks the code to end a call early. It decides how the call ends, and one that has ended is
    /// left as it is.
    pub(crate) fn cancel_call(&self, id: u64) {
        let held = self.held();
        if let Some(code) = held.code.as_ref().filter(|_| held.calls.waiting.contains_key(&id)) {
            code.tell(Told::CancelCall { id });
        }
    }

    /// Forgets what the code saved, so that the pane is as it was first made.
    fn forget(&self, held: &mut Held) {
        let before = std::mem::take(&mut held.fields);
        let revision = held.history.revision();
        held.history.fields_changed(&before, &JsonMap::new());
        held.focus = None;
        self.call_pane(held, "");
        if held.history.revision() != revision {
            self.reports.send(self.serial, Reported::TypeNews);
        }
        self.persister.changed();
    }

    fn update(&self, run: u64, update: Update) -> bool {
        let Update { fields, focus, frame, title, events, answers, notice, waits_for } = update;
        let Some(mut held) = self.held_by(run) else { return false };
        let revision = held.history.revision();
        let mut changed = false;
        if let Some(fields) = fields.filter(|fields| *fields != held.fields) {
            let before = std::mem::replace(&mut held.fields, fields);
            let Held { fields, history, .. } = &mut *held;
            history.fields_changed(&before, fields);
            changed = true;
        }
        if let Some(focus) = focus.map(|focus| Some(focus).filter(|focus| !focus.is_empty()))
            && focus != held.focus
        {
            held.focus = focus;
            changed = true;
        }
        let drawn = frame.filter(|_| self.screen.is_some());
        let says = drawn.is_some() || notice.is_some() || waits_for.is_some();
        if let Some(frame) = drawn {
            let before = held.drawing.lists();
            held.drawing.set_frame(frame);
            let after = held.drawing.lists();
            for (_, list) in &after {
                if !has(&before, list) {
                    list.on_screen(held.is_on_screen);
                }
            }
            // The type may keep one that it draws no more, and nobody sees that.
            for (_, list) in &before {
                if !has(&after, list) {
                    list.on_screen(false);
                }
            }
            held.fault = None;
        }
        if notice.is_some() {
            held.notice = notice.map(kept_to_show);
        }
        if let Some(waits_for) = waits_for {
            held.waits_for = Some(waits_for).filter(|words| !words.is_empty()).map(kept_to_show);
        }
        if says {
            self.say(&mut held);
        }
        self.tell_takes_text(&mut held);
        if let Some(title) = title {
            changed |= self.call_pane(&mut held, &title);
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

    /// Gives the pane the title its type has for it, and says whether that is another. Under the
    /// lock, so that two titles arrive in the order they were given.
    fn call_pane(&self, held: &mut Held, title: &str) -> bool {
        let title = display_text(title);
        let changed = title != held.title;
        held.title.clone_from(&title);
        self.reports.send(self.serial, Reported::TypeTitle(title));
        changed
    }

    /// Never says which key, since a person may have typed a secret.
    fn key_was_slow(&self, run: u64, took: KeySteps) {
        let ms = |step: Duration| u64::try_from(step.as_millis()).unwrap_or(u64::MAX);
        log::warn(
            "daemon.type.slow_key",
            fields! {
                "pane" => &self.pane,
                "type" => &self.identity.name,
                "run" => run,
                "total_ms" => ms(took.total()),
                "waiting_ms" => ms(took.waiting),
                "handler_ms" => ms(took.handler),
                "draw_ms" => ms(took.draw),
                "sending_ms" => ms(took.sending),
                "impact" => "the person waited for the pane to follow the key",
                "check" => "the longest step. Waiting is for the code to finish what came before, \
                             or for a list to load. A program's handler ends with the first \
                             update that names the key as handled",
            },
        );
    }

    fn works_again(&self, run: u64) {
        if let Some(mut held) = self.held_by(run)
            && held.fault.take().is_some()
        {
            self.say(&mut held);
        }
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

    /// The lists in the pane by their ids, from the top.
    pub(crate) fn lists(&self) -> Vec<(String, Arc<dyn ListSource>)> {
        self.held().drawing.lists()
    }

    /// The list that find searches. None when the pane shows none.
    pub(crate) fn searched(&self) -> Option<Searched> {
        let held = self.held();
        held.drawing.searched(held.focus.as_deref())
    }

    /// Gives a search of the pane its number. The one before it has then lost its asker.
    pub(crate) fn begin_find(&self) -> u64 {
        self.finds.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(crate) fn is_newest_find(&self, number: u64) -> bool {
        self.finds.load(Ordering::Relaxed) == number
    }

    /// Moves a list to an item, by its position among those that the list's filter leaves.
    pub(crate) fn reveal(&self, list: &str, index: usize) -> Result<(), String> {
        let mut held = self.held();
        let asked = vec![RowsInput::Reveal { list: list.to_string(), index }];
        let running = held.code.clone().filter(|_| held.waiting.is_none() && held.fault.is_none());
        let entered = running.map(|code| self.enter(&mut held, &*code, asked, CameAt::now(), None));
        match entered {
            Some(Ok(())) => Ok(()),
            Some(Err(_)) => Err("the pane's type is behind, so its list did not move".to_string()),
            None => Err("the pane's type is not running, so its list did not move".to_string()),
        }
    }

    /// Hears whether a window shows the pane.
    pub(crate) fn on_screen(&self, is_on_screen: bool) {
        let mut held = self.held();
        if std::mem::replace(&mut held.is_on_screen, is_on_screen) == is_on_screen {
            return;
        }
        for (_, list) in held.drawing.lists() {
            list.on_screen(is_on_screen);
        }
        if let Some(code) = &held.code {
            code.tell(Told::OnScreen(is_on_screen));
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
        if held.latest.running == Some(id) {
            held.latest.running = None;
            if let CallEnd::Refused(why) | CallEnd::Unknown(why) = end {
                log::info(
                    "daemon.type.latest_failed",
                    fields! { "pane" => &self.pane, "type" => &self.identity.name, "why" => why },
                );
            }
            tell_latest(held);
            return;
        }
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

    /// Draws again what has its colors from the theme.
    pub(crate) fn theme_changed(&self, screen: &PaneScreen) {
        self.held().drawing.theme_changed(screen);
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

impl View {
    /// Hears that the pane's own program is on a grid of another size.
    pub(crate) fn resized(&self, grid: Grid) {
        let mut held = self.held();
        if held.size != Some(grid.into()) {
            held.tell_resized(grid);
        }
    }
}

/// Whether an event is a key somebody pressed, or bound to text of their own, or a `pane send`,
/// whose sender would read an old notice as the answer.
fn presses(event: &Event) -> bool {
    match event {
        Event::TypeKey(_)
        | Event::Send(_)
        | Event::Perform(input_event::Perform { action: Some(_), .. }) => true,
        Event::Key(key) => key.action() != proto::KeyAction::Release,
        _ => false,
    }
}

impl Held {
    /// What there is to say in the pane, which is `behind` while the code has too much to do.
    fn said(&self, behind: &str) -> Option<String> {
        let behind = self.queue.is_behind().then(|| behind.to_string());
        let fault = || self.fault.as_ref().map(|fault| fault.why.clone());
        let said = behind.or_else(|| self.notice.clone()).or_else(fault);
        said.or_else(|| self.waits_for.clone())
    }

    /// Puts what there is to say at the bottom of the pane, once it is drawn. `plugin` is whose log
    /// has all of a fault.
    fn show_said(&mut self, plugin: Option<&str>) {
        let fault = self.fault.as_ref().filter(|_| self.notice.is_none());
        let restarts = fault.is_some_and(|fault| fault.restarts);
        let in_full = plugin.filter(|_| fault.is_some() && !self.queue.is_behind());
        let in_full = in_full.map(|plugin| format!("zeno plugin logs {plugin}"));
        let said = self.said(rows_input::BEHIND).map(|said| Row {
            right: if restarts { Row::dim(rows_input::RESTARTS).spans } else { Vec::new() },
            // Taken out as a control character otherwise, which would join two words.
            ..Row::plain(said.replace('\n', " "))
        });
        self.drawing.set_notice(said.map(|said| Notice { said, in_full }));
    }

    fn tell_resized(&mut self, grid: Grid) {
        self.size = Some(grid.into());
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
                title: String::new(),
            },
            screen,
            persister: Persister::new("/nonexistent/state.json".into(), true),
            reports: Reports::channel().0,
            daemon: String::new(),
            is_on_screen: true,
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
            view.start(Ok(Some(Arc::new(Overheard { started, told }))), false).unwrap();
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
    fn of_calls_that_only_follow_the_newest_runs_once_the_one_before_it_ends() {
        let heard = Heard::start();
        let code = heard.started.recv().unwrap();
        let shows = |line: u64| Call {
            method: "show".into(),
            args: JsonMap::from_iter([("line".to_string(), line.into())]),
            caller: None,
            through: Vec::new(),
        };
        let told = || -> Vec<(u64, Call)> {
            let told = heard.told.try_iter().filter_map(|told| match told {
                Told::Call { id, call } => Some((id, call)),
                _ => None,
            });
            told.collect()
        };
        for line in 0..200 {
            heard.view.call_latest(shows(line));
        }
        let first = told();
        assert_eq!(first.iter().map(|(_, call)| call.clone()).collect::<Vec<_>>(), [shows(0)]);
        assert!(code.update(answer(first[0].0, CallEnd::Refused("No such line.".into()))));
        let last = told();
        assert_eq!(last.iter().map(|(_, call)| call.clone()).collect::<Vec<_>>(), [shows(199)]);

        heard.view.call_latest(shows(200));
        heard.view.close();
        assert_eq!(told(), [], "it waits for the code to run again");
        assert_eq!(heard.ends(), [], "nobody is told how one ended");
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
    fn a_start_is_the_pane_s_until_another_follows_or_the_pane_closes() {
        let heard = Heard::start();
        let first = heard.started.recv().unwrap();
        assert!(first.is_current());
        let (started, starts) = channel();
        let code = Overheard { started, told: channel().0 };
        heard.view.start(Ok(Some(Arc::new(code))), false).unwrap();
        let second = starts.recv().unwrap();
        assert!(!first.is_current() && second.is_current());
        heard.view.close();
        assert!(!second.is_current());
    }

    #[test]
    fn code_whose_start_is_overtaken_hears_whether_the_pane_is_gone() {
        type Overtakes = fn(&View);

        #[derive(Debug)]
        struct Overtaken {
            by: Overtakes,
            view: Arc<View>,
            told: Sender<Told>,
        }

        impl Code for Overtaken {
            fn start(&self, _pane: &str, _: ViewHandle) -> Result<Arc<dyn Behavior>, String> {
                (self.by)(&self.view);
                Ok(Arc::new(Overheard { started: channel().0, told: self.told.clone() }))
            }
        }

        let cases: [(Overtakes, bool); 2] = [(View::pause, true), (View::close, false)];
        for (by, restarts) in cases {
            let (view, (told, hears)) = (view(None), channel());
            let code = Overtaken { by, view: Arc::clone(&view), told };
            assert!(view.start(Ok(Some(Arc::new(code))), false).is_err());
            assert_eq!(hears.try_iter().collect::<Vec<_>>(), [Told::Closing { restarts }]);
        }
    }

    #[test]
    fn a_call_open_when_its_code_stops_is_unknown() {
        let heard = Heard::start();
        let code = heard.started.recv().unwrap();
        let id = heard.call();
        heard.view.close();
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
        view.start(Ok(Some(Arc::new(FailsAtOnce))), false).unwrap();

        // A new size draws the pane again from what the view holds.
        view.resize(&screen, Grid { cols: 30, ..GRID });
        let shown = screen.screen();
        assert_eq!(
            shown.rows(shown.oldest_row(), 2).lines,
            ["Broken at once.", "Enter restarts, r starts over"]
        );
    }
}

#[cfg(test)]
mod key_tests {
    use std::path::PathBuf;
    use std::sync::mpsc::Receiver;

    use serde_json::json;

    use super::*;
    use crate::effects::Report;

    /// Code that keeps what it is told, or does not start.
    #[derive(Debug, Default)]
    struct Listening {
        told: Arc<Heard>,
        refuses: bool,
    }

    #[derive(Debug, Default)]
    struct Heard {
        told: Mutex<Vec<Told>>,
        view: Mutex<Option<ViewHandle>>,
    }

    impl Behavior for Heard {
        fn tell(&self, told: Told) {
            self.told.lock().unwrap().push(told);
        }
    }

    impl Code for Listening {
        fn start(&self, _pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String> {
            if self.refuses {
                return Err("It does not start.".to_string());
            }
            *self.told.view.lock().unwrap() = Some(view);
            Ok(Arc::clone(&self.told) as Arc<dyn Behavior>)
        }
    }

    struct Shell {
        view: Arc<View>,
        heard: Arc<Heard>,
        reports: Receiver<Report>,
        sender: Reports,
    }

    impl Shell {
        /// A pane with a shell whose type saved a field, and a queue of `depth` reports.
        fn new(depth: usize) -> Shell {
            let (sender, reports) = Reports::with_depth(depth);
            let view = View::new(ViewOf {
                pane: "p1".to_string(),
                serial: 1,
                saved: persist::PaneType {
                    identity: TypeIdentity { name: "notes.pad".into(), source: "local".into() },
                    args: JsonMap::new(),
                    fields: JsonMap::from_iter([("draft".to_string(), json!("kept"))]),
                    focus: Some("editor".to_string()),
                    title: "Draft".to_string(),
                },
                screen: None,
                persister: Persister::new(PathBuf::from("/nonexistent/state.json"), true),
                reports: sender.clone(),
                daemon: String::new(),
                is_on_screen: true,
            });
            Shell { view, heard: Arc::default(), reports, sender }
        }

        fn start(&self, over: bool) -> Result<(), String> {
            let told = Arc::clone(&self.heard);
            self.view.start(Ok(Some(Arc::new(Listening { told, refuses: false }))), over)
        }

        fn code(&self) -> ViewHandle {
            self.heard.view.lock().unwrap().clone().expect("the code has started")
        }

        fn told(&self) -> Vec<Told> {
            std::mem::take(&mut *self.heard.told.lock().unwrap())
        }

        fn press(&self, chord: &str) -> Result<(), Dropped> {
            self.view.input(pressed(chord), None)
        }

        fn keys(&self) -> Vec<String> {
            let keys = |told| match told {
                Told::Key { chord, .. } => Some(chord),
                _ => None,
            };
            self.told().into_iter().filter_map(keys).collect()
        }

        /// What the header was last told to say, and whether that is a fault.
        fn says(&self) -> Option<(String, bool)> {
            let last = self.reports.try_iter().last().expect("the header was told nothing");
            match last.what {
                Reported::TypeNotice(said) => said.map(|said| (said.text, said.fault)),
                other => panic!("not a notice: {other:?}"),
            }
        }
    }

    fn pressed(chord: &str) -> Event {
        Event::TypeKey(input_event::TypeKey { chord: chord.into() })
    }

    fn sent(chord: &str) -> proto::InputEvent {
        proto::InputEvent { input: Some(pressed(chord)), ..proto::InputEvent::default() }
    }

    #[test]
    fn keys_wait_for_a_start_that_is_on_its_way() {
        let shell = Shell::new(16);
        assert_eq!(shell.press("cmd+j"), Err(Dropped::NotRunning));
        shell.start(false).unwrap();
        shell.told();
        shell.view.pause();
        shell.press("cmd+j").unwrap();
        shell.press("cmd+k").unwrap();
        assert_eq!(shell.told(), [Told::Closing { restarts: true }]);

        shell.start(false).unwrap();
        let told = shell.told();
        assert!(matches!(told[0], Told::Open { .. }), "{told:?}");
        let keys = ["cmd+j", "cmd+k"].map(|chord| Told::Key {
            chord: chord.into(),
            came: CameAt::now(),
            place: Place::default(),
        });
        assert_eq!(told[1..], keys);
        shell.press("cmd+l").unwrap();
        assert_eq!(shell.keys(), ["cmd+l"], "a key that waited was told twice");
    }

    #[test]
    fn keys_do_not_wait_for_code_that_did_not_start() {
        let shell = Shell::new(16);
        shell.view.pause();
        shell.press("cmd+j").unwrap();
        assert!(shell.view.start(Err("No plugin provides it.".into()), false).is_err());
        assert!(shell.press("cmd+j").is_err());
        shell.start(false).unwrap();
        assert_eq!(shell.keys(), Vec::<String>::new());
    }

    #[test]
    fn only_so_many_keys_wait() {
        let shell = Shell::new(16);
        shell.view.pause();
        for _ in 0..rows_input::MOST {
            shell.press("cmd+j").unwrap();
        }
        assert!(shell.press("cmd+j").is_err());
        assert_eq!(shell.view.take_waiting().len(), rows_input::MOST);
        assert_eq!(
            shell.press("cmd+k"),
            Err(Dropped::NotRunning),
            "pressed once they were sent on"
        );
    }

    #[test]
    fn a_shell_whose_type_is_behind_says_so_and_takes_nothing_until_half_is_done() {
        let shell = Shell::new(16);
        shell.start(false).unwrap();
        shell.told();
        let drop_one = || shell.view.drop_files(vec![FileRef::default()], None);
        for _ in 1..rows_input::MOST {
            shell.press("cmd+j").unwrap();
        }
        drop_one().unwrap();
        assert_eq!(shell.press("cmd+j"), Err(Dropped::Behind));
        let why = drop_one().unwrap_err();
        assert!(why.contains("behind"), "{why}");
        let behind = "The type of this pane is behind. Its keys and the files you drop are ignored \
                      until it catches up.";
        assert_eq!(shell.says(), Some((behind.to_string(), false)));

        let mut waits = shell.told();
        assert_eq!(waits.len(), rows_input::MOST);
        waits.truncate(rows_input::MOST / 2 + 1);
        assert_eq!(shell.press("cmd+j"), Err(Dropped::Behind));
        waits.truncate(rows_input::MOST / 2);
        let last = shell.reports.try_iter().last().map(|last| last.what);
        assert!(matches!(last, Some(Reported::TypeCaughtUp)), "{last:?}");
        shell.view.caught_up();
        assert_eq!(shell.says(), None);
        shell.press("cmd+k").unwrap();
        assert_eq!(shell.keys(), ["cmd+k"]);
    }

    #[test]
    fn keys_wait_behind_those_of_the_daemon_handing_over() {
        let shell = Shell::new(16);
        shell.view.wait_for_predecessor();
        shell.start(false).unwrap();
        shell.press("cmd+k").unwrap();
        assert_eq!(shell.keys(), Vec::<String>::new(), "told before the earlier ones");
        shell.view.follow_predecessor(vec![sent("cmd+j")]);
        assert_eq!(shell.keys(), ["cmd+j", "cmd+k"]);
        shell.press("cmd+l").unwrap();
        shell.view.follow_predecessor(vec![sent("cmd+j")]);
        assert_eq!(shell.keys(), ["cmd+l"]);
    }

    #[test]
    fn a_handoffs_keys_reach_a_type_started_only_afterwards() {
        let shell = Shell::new(16);
        shell.view.wait_for_predecessor();
        shell.view.follow_predecessor(vec![sent("cmd+j")]);
        shell.start(false).unwrap();
        assert_eq!(shell.keys(), ["cmd+j"]);
    }

    #[test]
    fn a_start_over_forgets_only_once_the_code_has_started() {
        let shell = Shell::new(16);
        let broken = Listening { refuses: true, ..Listening::default() };
        let refused = shell.view.start(Ok(Some(Arc::new(broken))), true);
        assert_eq!(refused, Err("It does not start.".to_string()));
        assert_eq!(shell.view.saved().fields["draft"], "kept");
        assert_eq!(shell.view.saved().focus.as_deref(), Some("editor"));
        assert_eq!(shell.view.saved().title, "Draft");

        shell.start(true).unwrap();
        assert!(shell.view.saved().fields.is_empty());
        assert_eq!(shell.view.saved().title, "");
        let told = shell.told();
        assert!(
            matches!(&told[0], Told::Open { fields, focus: None, .. } if fields.is_empty()),
            "{told:?}"
        );
    }

    #[test]
    fn a_title_is_saved_as_one_line() {
        let shell = Shell::new(16);
        shell.start(false).unwrap();
        assert_eq!(shell.view.saved().title, "Draft", "the code has not said another");
        shell.code().update(Update { title: Some("Two\n\u{1b}lines".into()), ..Update::default() });
        assert_eq!(shell.view.saved().title, "Twolines");
        let last = shell.reports.try_iter().last().expect("the title was told nobody");
        assert_eq!(last.what, Reported::TypeTitle("Twolines".into()));
    }

    #[test]
    fn a_fault_is_shown_over_an_older_notice() {
        let shell = Shell::new(16);
        shell.start(false).unwrap();
        shell.code().update(Update { notice: Some("Saved.".into()), ..Update::default() });
        assert_eq!(shell.says(), Some(("Saved.".into(), false)));
        shell.code().failed("It broke.".into());
        assert_eq!(shell.says(), Some(("It broke.".into(), true)));
    }

    #[test]
    fn a_long_wait_is_said_until_it_is_over_when_there_is_nothing_else_to_say() {
        let shell = Shell::new(16);
        shell.start(false).unwrap();
        let waits_for = |words: &str| {
            shell.code().update(Update { waits_for: Some(words.into()), ..Update::default() });
        };
        waits_for("Still waiting.");
        assert_eq!(shell.says(), Some(("Still waiting.".into(), false)));
        shell.code().update(Update { notice: Some("Saved.".into()), ..Update::default() });
        assert_eq!(shell.says(), Some(("Saved.".into(), false)));
        shell.view.key_pressed();
        assert_eq!(shell.says(), Some(("Still waiting.".into(), false)));
        waits_for("");
        assert_eq!(shell.says(), None);
    }

    #[test]
    fn what_a_full_queue_kept_from_the_header_is_said_at_the_next_key() {
        let shell = Shell::new(1);
        shell.start(false).unwrap();
        shell.says();
        shell.code().update(Update { notice: Some("Saved.".into()), ..Update::default() });
        shell.view.key_pressed();
        assert_eq!(shell.says(), Some(("Saved.".into(), false)), "the queue was not full");
        shell.view.key_pressed();
        assert_eq!(shell.says(), None);

        assert!(shell.sender.send(1, Reported::Title("busy".into())));
        shell.code().failed("It broke.".into());
        shell.reports.try_iter().for_each(drop);
        shell.view.key_pressed();
        assert_eq!(shell.says(), Some(("It broke.".into(), true)));
        shell.view.key_pressed();
        assert!(shell.reports.try_recv().is_err(), "a key with nothing to change reported");
    }
}
