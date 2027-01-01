//! One run of a program that powers a pane.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::{self, Debug};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};
use zeno_core::pane_type::Content;
use zeno_lua::command::ParamType;
use zeno_lua::declaration::{Declaration, check_message};
use zeno_lua::host::{Clock, IoFailure, OutputStream, SpawnBatch};
use zeno_lua::pane_code::{Answer, Call, CallEnd, Emitted, Queued, Told, Update};
use zeno_lua::pane_run::INPUT_WAIT;
use zeno_lua::program_type::CONTRACT;
use zeno_rows::{
    Bindings, Board, Bound, Clusters, Dropped, JsonMap, Kept, ListOf, ListSource, MemoryList,
    Outcome, Piece, Room, Size,
};

use crate::asking::{Answered, AskedList};
use crate::message::{self, Drawn, DrawnList, FromProgram, ItemsChange, PageOf};
use crate::read::Unknown;
use crate::reply::Reply;
use crate::request::{Asker, Request, Work};
use crate::under_way::{MOST_WAITING, UnderWay};
use crate::waiting::{Changed, ToProgram, Waiting, size_json};

/// Has the driver looked at again, since somebody asked a list of the program's for items. It may
/// be called from any thread, and neither waits nor calls the driver.
#[derive(Clone)]
pub struct Wake(pub Arc<dyn Fn() + Send + Sync>);

impl Debug for Wake {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        to.write_str("Wake")
    }
}

/// An input, and when it came on the clock.
#[derive(Debug)]
struct Came {
    queued: Queued,
    at: Duration,
}

/// The clock that waits are measured on.
struct Waits(Arc<dyn Clock>);

impl Debug for Waits {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        to.write_str("Waits")
    }
}

/// What the file of a type says that a run of its program needs.
#[derive(Debug, Clone)]
pub struct Program {
    /// The type's whole name, such as `files.browser`.
    pub pane_type: String,
    pub declaration: Arc<Declaration>,
    /// Each chord with a name: that of a list's command, or one that the program is told.
    pub keys: BTreeMap<String, String>,
}

/// The pane's machine.
#[derive(Debug, Clone)]
pub struct Machine {
    /// The identity of its daemon.
    pub daemon: String,
    pub name: String,
    pub home: String,
}

/// The pane as the run finds it.
#[derive(Debug, Clone)]
pub struct Opening {
    pub pane: String,
    pub machine: Machine,
    pub args: JsonMap,
    /// The fields as they were last saved, empty in a new pane.
    pub fields: JsonMap,
    pub focus: Option<String>,
    /// Always set for a pane that holds rows, and for a shell once it is known.
    pub size: Option<Size>,
    pub on_screen: bool,
}

#[derive(Debug, Clone)]
pub struct Limits {
    /// The most that the pane's fields may take as JSON.
    pub fields_bytes: usize,
    /// What the items that Zeno keeps for the pane may take.
    pub lists_bytes: usize,
}

/// When a key came and when the program was told of it.
#[derive(Debug, Clone, Copy)]
struct ToldKey {
    seq: u64,
    came: Instant,
    told: Instant,
}

/// A key that the program has handled, or that needed none of it.
#[derive(Debug, Clone, Copy)]
pub struct HandledKey {
    pub came: Instant,
    pub told: Instant,
    pub handled: Instant,
}

/// The most keys that are remembered for a program that handles none.
const MOST_TIMED: usize = 1_000;

/// Zeno's end of the messages with one run of a program.
#[derive(Debug)]
pub struct Driver {
    program: Program,
    asker: Asker,
    limits: Limits,
    bindings: Bindings,
    wake: Wake,
    clock: Waits,
    room: Room,
    state: Pane,
    /// The piece that had the keys before the program first drew.
    saved_focus: Option<String>,
    waiting: Waiting,
    /// The number of the last message to the program.
    seq: u64,
    /// The number of the message that last told of each field that Zeno changed.
    field_told: BTreeMap<String, u64>,
    focus_told: u64,
    /// The calls that the program has heard of and not answered, by the number of the message.
    calls: BTreeMap<u64, (u64, Call)>,
    under_way: UnderWay,
    /// The keys that the program was told of and has not handled, in order.
    told_keys: VecDeque<ToldKey>,
    handled_key: Option<HandledKey>,
    /// What an input means to the program, which hears of it once the lists are where their moves
    /// take them.
    due: Option<(Outcome, Came)>,
    /// The inputs after that one.
    kept_inputs: VecDeque<Came>,
    /// What is wrong with one of those, found as it was done.
    wrong_input: Option<String>,
    /// What the pane has yet to hear.
    news: Update,
    is_changed: bool,
    /// `close` has left, and nothing comes after it.
    is_closed: bool,
    unknown: Unknown,
}

/// What an update changes, and what one that is not valid leaves as it was.
#[derive(Debug, Clone)]
struct Pane {
    /// Set for a pane that holds rows.
    board: Option<Board>,
    fields: JsonMap,
    sources: BTreeMap<String, Source>,
}

#[derive(Debug, Clone)]
enum Source {
    Kept(Arc<MemoryList>),
    Asked(Arc<AskedList>),
}

impl Source {
    fn list(&self) -> Arc<dyn ListSource> {
        match self {
            Source::Kept(list) => Arc::clone(list) as _,
            Source::Asked(list) => Arc::clone(list) as _,
        }
    }
}

/// What the program wants besides what the pane now holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Wants {
    Nothing,
    /// The pane is to close.
    Close,
    /// This is to be done, and [`Driver::answer`] or [`Driver::list_opened`] told how it ended.
    Work {
        id: u64,
        work: Work,
    },
    /// The request is not wanted any more, or the list that it opened. It has its answer.
    Cancel {
        id: u64,
    },
}

impl Driver {
    /// Begins a run. The saved fields that do not fit the type any more are left out, and named.
    pub fn new(
        program: Program,
        limits: Limits,
        wake: Wake,
        clock: Arc<dyn Clock>,
        clusters: Clusters,
        opening: Opening,
    ) -> (Driver, Vec<String>) {
        let keys = program.keys.iter().map(|(chord, name)| {
            let is_command = Board::is_command(name);
            let does = if is_command { Bound::Command(name.clone()) } else { Bound::Function };
            (chord.clone(), does)
        });
        let (bindings, _) = Bindings::read(keys);
        let has_rows = program.declaration.content == Content::Rows;
        let (fields, dropped) = program.declaration.starting_fields(&opening.fields);
        let mut waiting = Waiting::default();
        waiting.push(ToProgram::Open(open_message(&program, &opening, &fields)));
        let driver = Driver {
            asker: Asker::new(opening.pane, opening.machine),
            bindings,
            wake,
            clock: Waits(clock),
            room: Room::new(limits.lists_bytes),
            limits,
            state: Pane {
                board: opening.size.filter(|_| has_rows).map(|size| Board::new(size, clusters)),
                fields,
                sources: BTreeMap::new(),
            },
            saved_focus: opening.focus,
            waiting,
            seq: 0,
            told_keys: VecDeque::new(),
            handled_key: None,
            field_told: BTreeMap::new(),
            focus_told: 0,
            calls: BTreeMap::new(),
            under_way: UnderWay::default(),
            due: None,
            kept_inputs: VecDeque::new(),
            wrong_input: None,
            news: Update::default(),
            is_changed: false,
            is_closed: false,
            unknown: Unknown::default(),
            program,
        };
        (driver, dropped)
    }

    /// Takes what happened in the pane. An error is what is wrong with the type.
    pub fn tell(&mut self, told: Told) -> Result<(), String> {
        let done = self.take(told);
        self.take_kept_inputs();
        done
    }

    fn take(&mut self, told: Told) -> Result<(), String> {
        match told {
            Told::Input(queued) => {
                if queued.is_key() {
                    self.end_a_long_wait();
                }
                let at = self.clock.0.monotonic();
                return self.input(Came { queued, at });
            }
            Told::Key { chord, came } => {
                if let Some(name) = self.program.keys.get(&chord).cloned() {
                    self.waiting.push(ToProgram::Key { name, chord, came, queued: None });
                }
            }
            Told::Drop { files } => {
                let drop = ToProgram::Drop { files, list: None, item: None, queued: None };
                self.waiting.push(drop);
            }
            Told::Resized(size) => {
                self.waiting.push(ToProgram::Resize(size));
                return self.changing(|state| {
                    if let Some(board) = &mut state.board {
                        board.resize(size);
                    }
                    Ok(())
                });
            }
            Told::Focused => {
                if let Some(board) = &self.state.board {
                    board.reload();
                }
            }
            Told::SourceChanged => return self.changing(|_| Ok(())),
            Told::Call { id, call } => self.waiting.push(ToProgram::Call { id, call }),
            Told::CancelCall { id } => self.cancel(id),
            Told::OnScreen(on_screen) => self.waiting.push(ToProgram::Shown { on_screen }),
            Told::Closing { restarts } => {
                self.drop_inputs();
                self.waiting.push(ToProgram::Close { restarts });
            }
            Told::Open { .. } => {}
        }
        Ok(())
    }

    fn cancel(&mut self, id: u64) {
        if self.waiting.withdraw(id) {
            let end = CallEnd::Refused("it was canceled before it began".to_string());
            self.news.answers.push(Answer { id, end });
        } else if self.calls.values().any(|(call, _)| *call == id) {
            self.waiting.push(ToProgram::Cancel { id });
        }
    }

    /// Drops the move that the inputs have waited for too long, and them with it. Without the move
    /// they would act on the item that the person has left.
    fn end_a_long_wait(&mut self) {
        let Some((_, first)) = &self.due else { return };
        if self.clock.0.monotonic().saturating_sub(first.at) < INPUT_WAIT {
            return;
        }
        self.drop_inputs();
        if let Some(board) = &mut self.state.board {
            board.drop_moves();
        }
    }

    fn drop_inputs(&mut self) {
        let due = self.due.take().map(|(_, came)| came);
        for came in due.into_iter().chain(std::mem::take(&mut self.kept_inputs)) {
            came.queued.ignored();
        }
    }

    /// Goes on with the inputs that wait, as far as the lists have come.
    fn take_kept_inputs(&mut self) {
        if self.state.board.as_ref().is_some_and(Board::is_moving) {
            return;
        }
        if let Some((outcome, came)) = self.due.take() {
            self.tell_of_input(outcome, came.queued);
        }
        while self.due.is_none()
            && let Some(came) = self.kept_inputs.pop_front()
        {
            if let Err(wrong) = self.input(came) {
                self.wrong_input.get_or_insert(wrong);
            }
        }
    }

    /// What is wrong with an input that had waited, since this was last asked.
    pub fn wrong_input(&mut self) -> Option<String> {
        self.wrong_input.take()
    }

    /// Does what an input asks. One that the program is told of waits while a list moves, so that
    /// Down and then Return act on one row, and those after it wait in turn.
    fn input(&mut self, came: Came) -> Result<(), String> {
        if self.due.is_some() {
            self.kept_inputs.push_back(came);
            return Ok(());
        }
        let Some(input) = came.queued.input().cloned() else { return Ok(()) };
        let mut outcome = Outcome::Ignored;
        let mut waits = false;
        let bindings = self.bindings.clone();
        let done = self.changing(|Pane { board, fields, .. }| {
            if let Some(board) = board {
                outcome = board.input(input, &bindings, fields)?;
                let is_told = matches!(
                    outcome,
                    Outcome::Run { .. }
                        | Outcome::Submit { .. }
                        | Outcome::Cancel { .. }
                        | Outcome::Drop(_)
                );
                waits = is_told && board.is_moving();
            }
            Ok(())
        });
        if let Err(wrong) = done {
            // So that a Return sent with a text that does not fit is not done either.
            came.queued.ignored();
            return Err(wrong);
        }
        if waits {
            self.due = Some((outcome, came));
        } else {
            self.tell_of_input(outcome, came.queued);
        }
        Ok(())
    }

    fn tell_of_input(&mut self, outcome: Outcome, queued: Queued) {
        match outcome {
            Outcome::Ignored => queued.ignored(),
            Outcome::Done => {
                if let Some(came) = queued.typed_at() {
                    let now = Instant::now();
                    self.time_handled(HandledKey { came: came.at(), told: now, handled: now });
                }
            }
            Outcome::Run { chord } => {
                let came = queued.came();
                if let Some(name) = self.program.keys.get(&chord).cloned() {
                    self.waiting.push(ToProgram::Key { name, chord, came, queued: Some(queued) });
                }
            }
            Outcome::Submit { id, text } => {
                self.waiting.push(ToProgram::Submit { input: id, text, queued });
            }
            Outcome::Cancel { id } => {
                self.waiting.push(ToProgram::InputCanceled { input: id, queued });
            }
            Outcome::Drop(Dropped { files, list, item }) => {
                let item = item.map(|item| item.key());
                self.waiting.push(ToProgram::Drop { files, list, item, queued: Some(queued) });
            }
        }
    }

    /// Does `change` to what the pane holds, moves the lists to where that leaves them, and has
    /// the program told which fields are different then. An error undoes it all.
    fn changing(
        &mut self,
        change: impl FnOnce(&mut Pane) -> Result<(), String>,
    ) -> Result<(), String> {
        let was = self.state.clone();
        let done = change(&mut self.state).and_then(|()| {
            self.state.settle();
            self.still_fits(&was.fields)
        });
        if let Err(wrong) = done {
            self.undo(was, Vec::new());
            return Err(wrong);
        }
        self.tell_changed(&was.fields, was.focus());
        self.is_changed = true;
        Ok(())
    }

    /// Checks the fields that took the place of `was`. Before the program has first drawn, those
    /// that have to have a value may have none.
    fn still_fits(&self, was: &JsonMap) -> Result<(), String> {
        if self.state.fields == *was {
            return Ok(());
        }
        if self.program.declaration.missing(was).is_none() {
            self.state.check_all_there(&self.program)?;
        }
        self.check_values(was)
    }

    /// Checks that each field which is not as it `was` has a value of its type, and that they are
    /// not too much. What a list puts in a field is the key of an item, which can be anything.
    fn check_values(&self, was: &JsonMap) -> Result<(), String> {
        let is = &self.state.fields;
        for (name, value) in is.iter().filter(|(name, value)| was.get(*name) != Some(value)) {
            let fits = self.program.declaration.field(name)?.fits(value);
            fits.map_err(|wrong| format!("a list's item does not fit its field: {wrong}"))?;
        }
        let (size_bytes, most_bytes) =
            (Json::Object(is.clone()).to_string().len(), self.limits.fields_bytes);
        if size_bytes > most_bytes {
            return Err(format!(
                "`fields`: the pane's fields would be {size_bytes} bytes as JSON, and the most is \
                 {most_bytes}"
            ));
        }
        Ok(())
    }

    fn undo(&mut self, was: Pane, kept: KeptLists) {
        for (list, kept) in kept {
            list.put_back(kept);
        }
        self.state = was;
        // What an ask of the change replaced is asked again.
        if let Some(board) = &mut self.state.board {
            board.settle(&mut self.state.fields.clone());
        }
    }

    /// Has the program told what is different from these fields and this focus.
    fn tell_changed(&mut self, was: &JsonMap, focus_was: Option<&str>) {
        let is = &self.state.fields;
        let new = is.iter().filter(|(name, value)| was.get(*name) != Some(value));
        let new = new.map(|(name, value)| (name.clone(), value.clone()));
        let gone = was.keys().filter(|name| !is.contains_key(*name));
        let fields: JsonMap = new.chain(gone.map(|name| (name.clone(), Json::Null))).collect();
        let focus = self.state.focus().filter(|focus| Some(*focus) != focus_was);
        let focus = focus.map(str::to_string);
        if !fields.is_empty() || focus.is_some() {
            self.waiting.push(ToProgram::Changed(Changed { fields, focus }));
        }
    }

    /// The next line to write to the program, without its line break.
    pub fn next_line(&mut self) -> Option<String> {
        if self.is_closed {
            return None;
        }
        let seq = self.seq + 1;
        let message = if let Some(message) = self.waiting.pop() {
            self.left(&message, seq)
        } else {
            let mut asked = self.state.sources.iter().filter_map(|(name, source)| match source {
                Source::Asked(list) => list.next_ask(seq, name),
                Source::Kept(_) => None,
            });
            let mut ask = asked.next()?;
            ask.insert("seq".to_string(), seq.into());
            Json::Object(ask)
        };
        self.seq = seq;
        Some(message.to_string())
    }

    /// Remembers what a message told the program.
    fn left(&mut self, message: &ToProgram, seq: u64) -> Json {
        let came = match message {
            ToProgram::Key { came, .. } => Some(*came),
            ToProgram::Submit { queued, .. } | ToProgram::InputCanceled { queued, .. } => {
                Some(queued.came())
            }
            _ => None,
        };
        if let Some(came) = came {
            if self.told_keys.len() == MOST_TIMED {
                self.told_keys.pop_front();
            }
            self.told_keys.push_back(ToldKey { seq, came: came.at(), told: Instant::now() });
        }
        let mut call_seq = None;
        match message {
            ToProgram::Changed(Changed { fields, focus }) => {
                self.field_told.extend(fields.keys().map(|name| (name.clone(), seq)));
                if focus.is_some() {
                    self.focus_told = seq;
                }
            }
            ToProgram::Call { id, call } => {
                self.calls.insert(seq, (*id, call.clone()));
            }
            ToProgram::Cancel { id } => {
                let call = self.calls.iter().find(|(_, (call, _))| call == id);
                call_seq = call.map(|(seq, _)| *seq);
            }
            ToProgram::Key { .. }
            | ToProgram::Submit { .. }
            | ToProgram::InputCanceled { .. }
            | ToProgram::Drop { .. } => {
                self.under_way.did(seq);
            }
            ToProgram::Answer { id, .. } => self.under_way.told(*id),
            ToProgram::Close { .. } => self.is_closed = true,
            _ => {}
        }
        message.written(seq, call_seq)
    }

    /// Takes a line that the program wrote. An error says what is wrong with it, and it changed
    /// nothing then.
    pub fn read(&mut self, line: &[u8]) -> Result<Wants, String> {
        match message::read(line, &self.unknown, &self.asker)? {
            None => {}
            Some(FromProgram::Close) => return Ok(Wants::Close),
            Some(FromProgram::Request(request)) => return self.request(request),
            Some(FromProgram::Cancel { id }) => return Ok(self.cancel_request(id)),
            Some(FromProgram::Page(page)) => {
                let done = self.page(page);
                self.take_kept_inputs();
                done?;
            }
            Some(FromProgram::Update(update)) => {
                let (was, saved_focus) = (self.state.clone(), self.saved_focus.clone());
                let mut kept = Vec::new();
                if let Err(wrong) = self.update(*update, &mut kept) {
                    self.saved_focus = saved_focus;
                    self.undo(was, kept);
                    return Err(wrong);
                }
                self.take_kept_inputs();
            }
        }
        Ok(Wants::Nothing)
    }

    fn request(&mut self, request: Request) -> Result<Wants, String> {
        let Request { id, during, work } = request;
        let reply = if self.under_way.begin(id)? {
            match work.and_then(|work| self.allowed(work, during)) {
                Ok(work) => return Ok(Wants::Work { id, work }),
                Err(wrong) => Reply::failed("invalid", wrong),
            }
        } else {
            Reply::failed("too_many", format!("{MOST_WAITING} requests wait for an answer"))
        };
        self.answer(id, reply);
        Ok(Wants::Nothing)
    }

    /// Checks what a request refers to against what there is, and adds to a call the panes that
    /// wait for it.
    fn allowed(&self, mut work: Work, during: Option<u64>) -> Result<Work, String> {
        match (&mut work, during) {
            (Work::Call { call, .. }, Some(during)) => {
                let (_, led_here) = self
                    .calls
                    .get(&during)
                    .ok_or_else(|| format!("`during`: no call {during} waits for an answer"))?;
                call.through.clone_from(&led_here.through);
                call.through.push(self.asker.pane.clone());
            }
            (Work::Ask(_), Some(during)) if !self.under_way.is_of_person(during) => {
                return Err(format!(
                    "`during`: the message {during} is not one of the last that told of a key, an \
                     input or a drop"
                ));
            }
            (Work::ReadList { list, .. }, _) if !self.under_way.is_list(*list) => {
                return Err(format!("`list`: no list {list} is open"));
            }
            _ => {}
        }
        Ok(work)
    }

    fn cancel_request(&mut self, id: u64) -> Wants {
        if self.under_way.close(id) {
            self.waiting.forget_list(id);
        } else if self.under_way.waits(id) {
            self.answer(id, Reply::of_failure(IoFailure::new("cancelled")));
        } else {
            // Its answer crossed this on the way.
            return Wants::Nothing;
        }
        Wants::Cancel { id }
    }

    /// Answers a request. One that has its answer keeps that.
    pub fn answer(&mut self, id: u64, reply: Reply) {
        if self.under_way.answered(id) {
            self.waiting.push(ToProgram::Answer { id, reply });
        }
    }

    /// Answers a request for a list, which is open from now until the program cancels it.
    pub fn list_opened(&mut self, id: u64) {
        if self.under_way.opened(id) {
            self.waiting.push(ToProgram::Answer { id, reply: Reply::done(JsonMap::new()) });
        }
    }

    /// Says that a list which the program opened has something newer.
    pub fn list_changed(&mut self, id: u64) {
        if self.under_way.is_list(id) {
            self.waiting.push(ToProgram::ListChanged { id });
        }
    }

    /// Gives the program output of the command that a request started.
    pub fn lines(&mut self, id: u64, batch: SpawnBatch) {
        let SpawnBatch { lines, stream, truncated, .. } = batch;
        if self.under_way.waits(id) {
            let text = |line: Vec<u8>| match String::from_utf8(line) {
                Ok(line) => line,
                Err(other) => String::from_utf8_lossy(other.as_bytes()).into_owned(),
            };
            self.waiting.push(ToProgram::Lines {
                id,
                stream: stream.unwrap_or(OutputStream::Stdout),
                lines: lines.into_iter().map(text).collect(),
                truncated,
            });
        }
    }

    /// Whether output of a request's command waits for the program to read it.
    pub fn has_lines(&self, id: u64) -> bool {
        self.waiting.has_lines(id)
    }

    /// About how much room the answers take that the program has not read.
    pub fn answers_bytes(&self) -> usize {
        self.waiting.answers_bytes()
    }

    fn page(&mut self, PageOf { ask, answer }: PageOf) -> Result<(), String> {
        if ask > self.seq {
            return Err(format!("`ask` names message {ask}, and the last was {}", self.seq));
        }
        let answers = self.state.sources.values().find_map(|source| match source {
            Source::Asked(list) if list.asked(ask) => Some(Arc::clone(list)),
            _ => None,
        });
        let Some(list) = answers else {
            // The list is gone from the pane, or a newer ask replaced this one.
            return answer.map(drop);
        };
        let answered = list.answer(ask, answer);
        if answered == Ok(Answered::Read) {
            return Ok(());
        }
        if let Err(wrong) = self.changing(|_| Ok(())) {
            list.fail(&wrong);
            self.changing(|_| Ok(()))?;
            return Err(wrong);
        }
        answered.map(drop)
    }

    fn update(&mut self, update: message::Update, kept: &mut KeptLists) -> Result<(), String> {
        let received = Instant::now();
        let message::Update { handled, fields, focus, pieces, items, act, .. } = update;
        if handled > self.seq {
            return Err(format!("`handled` is {handled}, and the last message was {}", self.seq));
        }
        let was = self.state.fields.clone();
        let keys_went_to = self.state.takes_keys();
        self.set_fields(fields, handled)?;
        let set = self.state.fields.clone();
        let mut focus_known = self.state.focus().map(str::to_string);
        if let Some(pieces) = pieces {
            self.set_pieces(pieces, kept)?;
        }
        for (at, change) in items.into_iter().enumerate() {
            let list = self.state.kept_list(&change.source);
            let list = list.map_err(|wrong| format!("`items[{at}].source`: {wrong}"))?;
            keep(kept, &list);
            let ItemsChange { items, sets, .. } = change;
            let done = if sets { list.set_made(items) } else { list.append_made(items) };
            done.map_err(|wrong| format!("`items[{at}]`: {wrong}"))?;
        }
        let moved_since = self.focus_told > handled || self.waiting.moves_focus();
        if let Some(focus) = focus.filter(|_| !moved_since) {
            let board = self.state.board.as_mut().ok_or(NO_ROWS)?;
            board.set_focus(&focus).map_err(|wrong| format!("`focus`: {wrong}"))?;
            focus_known = Some(focus);
        }
        self.state.settle();
        for (at, command) in act.iter().enumerate() {
            let Pane { board, fields, .. } = &mut self.state;
            let board = board.as_mut().ok_or(NO_ROWS)?;
            board.command(command, fields).map_err(|wrong| format!("`act[{at}]`: {wrong}"))?;
        }
        self.state.settle();
        self.state.check_all_there(&self.program)?;
        self.check_values(&was)?;
        let events = self.events(update.events)?;
        let answers = self.answers(update.answers)?;

        // Nothing past here can fail.
        while let Some(ToldKey { came, told, .. }) =
            self.told_keys.pop_front_if(|key| key.seq <= handled)
        {
            self.time_handled(HandledKey { came, told, handled: received });
        }
        self.news.events.extend(events);
        self.news.answers.extend(answers);
        self.news.title = update.title.or(self.news.title.take());
        self.news.notice = update.notice.or(self.news.notice.take());
        self.tell_changed(&set, focus_known.as_deref());
        if self.state.takes_keys() != keys_went_to {
            // They were meant for the piece that had the keys, except for files, which were dropped
            // on what was under the pointer.
            self.kept_inputs.retain(|came| {
                let stays = came.queued.is_drop();
                if !stays {
                    came.queued.ignored();
                }
                stays
            });
        }
        self.is_changed = true;
        Ok(())
    }

    /// Sets the fields that the program gives, but for those that Zeno has changed since the
    /// message that it has handled.
    fn set_fields(&mut self, fields: JsonMap, handled: u64) -> Result<(), String> {
        for (name, value) in fields {
            let field = self.program.declaration.field(&name)?;
            let value = match value {
                Json::Null => field.default.clone(),
                value => Some(field.fits(&value).map_err(|wrong| format!("`fields`: {wrong}"))?),
            };
            let told = self.field_told.get(&name).is_some_and(|told| *told > handled);
            if told || self.waiting.changes(&name) {
                continue;
            }
            match value {
                Some(value) => drop(self.state.fields.insert(name, value)),
                None => drop(self.state.fields.remove(&name)),
            }
        }
        Ok(())
    }

    fn set_pieces(&mut self, drawn: Vec<Drawn>, kept: &mut KeptLists) -> Result<(), String> {
        let was = std::mem::take(&mut self.state.sources);
        let mut pieces = Vec::with_capacity(drawn.len());
        for (at, piece) in drawn.into_iter().enumerate() {
            pieces.push(match piece {
                Drawn::Line(row) => Piece::Line(row),
                Drawn::Input(input) => {
                    let wrong = self.program.no_field(&input.field, &[ParamType::String]);
                    if let Some(wrong) = wrong {
                        return Err(format!("`pieces[{at}].field`: {wrong}"));
                    }
                    Piece::Input(input)
                }
                Drawn::List(list) => {
                    let list = self.list(*list, &was, kept);
                    Piece::List(list.map_err(|wrong| format!("`pieces[{at}]{wrong}"))?)
                }
            });
        }
        let board = self.state.board.as_mut().ok_or(NO_ROWS)?;
        let is_first = board.focus().is_none();
        board.set_pieces(pieces).map_err(|wrong| format!("`pieces`: {wrong}"))?;
        if let Some(focus) = self.saved_focus.take_if(|_| is_first) {
            // A piece that is gone since leaves the keys with the first list.
            let _ = board.set_focus(&focus);
        }
        Ok(())
    }

    /// The list that the program drew, over the source with its name. An error goes after the
    /// path of the piece.
    fn list(
        &mut self,
        drawn: DrawnList,
        was: &BTreeMap<String, Source>,
        kept: &mut KeptLists,
    ) -> Result<zeno_rows::List, String> {
        let DrawnList { source: name, asks, max_items, .. } = &drawn;
        let known = self.state.sources.get(name);
        let is_shared = known.is_some();
        let source = match (known.or_else(|| was.get(name)), asks) {
            (Some(Source::Asked(list)), true) => Source::Asked(Arc::clone(list)),
            (Some(Source::Kept(list)), false) => Source::Kept(Arc::clone(list)),
            (Some(_), _) if is_shared => {
                return Err(".asks`: another list has this `source` with another `asks`".into());
            }
            (_, true) => Source::Asked(Arc::new(AskedList::new(self.wake.clone()))),
            (_, false) => {
                let of = ListOf { key: Some("key".into()), text: None, max_items: *max_items };
                Source::Kept(Arc::new(MemoryList::new(of, self.room.clone())))
            }
        };
        if let Source::Kept(list) = &source {
            keep(kept, list);
            list.keep_at_most(*max_items);
        }
        self.state.sources.insert(name.clone(), source.clone());
        let list = drawn.over(source.list());
        for (part, field, kinds) in [
            ("selected", &list.selected, KEYS),
            ("top", &list.top, KEYS),
            ("filter", &list.filter, &[ParamType::String]),
            ("follow", &list.follow, &[ParamType::Bool]),
        ] {
            let wrong = field.as_ref().and_then(|field| self.program.no_field(field, kinds));
            if let Some(wrong) = wrong {
                return Err(format!(".{part}`: {wrong}"));
            }
        }
        Ok(list)
    }

    fn events(&self, given: Vec<(String, JsonMap)>) -> Result<Vec<Emitted>, String> {
        let events = given.into_iter().enumerate().map(|(at, (name, value))| {
            let event = self.program.declaration.event(&name, value);
            event.map_err(|wrong| format!("`events[{at}]`: {wrong}"))
        });
        events.collect()
    }

    /// The calls that ended, each of which the program has heard of. They wait no longer.
    fn answers(&mut self, given: Vec<(u64, CallEnd)>) -> Result<Vec<Answer>, String> {
        let mut answers: BTreeMap<u64, Answer> = BTreeMap::new();
        for (at, (seq, end)) in given.into_iter().enumerate() {
            let call = self.calls.get(&seq).filter(|_| !answers.contains_key(&seq));
            let Some((id, _)) = call else {
                return Err(format!("`answers[{at}].call`: no call {seq} waits for an answer"));
            };
            if let CallEnd::Done(result) = &end {
                check_message(&format!("`answers[{at}].result`"), result)?;
            }
            answers.insert(seq, Answer { id: *id, end });
        }
        self.calls.retain(|seq, _| !answers.contains_key(seq));
        for answer in answers.values() {
            self.waiting.forget_cancel(answer.id);
        }
        Ok(answers.into_values().collect())
    }

    /// Whether somebody waits to hear what the last lines from the program said, so that the pane
    /// is not to wait for more of them before [`Driver::update_pane`].
    pub fn has_news(&self) -> bool {
        !self.news.events.is_empty() || !self.news.answers.is_empty()
    }

    /// Whether [`Driver::update_pane`] has anything to give.
    pub fn is_changed(&self) -> bool {
        self.is_changed || self.has_news()
    }

    /// Has the next [`Driver::update_pane`] give what the pane holds, changed or not.
    pub fn draw_again(&mut self) {
        self.is_changed = true;
    }

    /// What the pane should now hold, if that changed.
    pub fn update_pane(&mut self) -> Option<Update> {
        if !self.is_changed() {
            return None;
        }
        self.is_changed = false;
        let mut update = std::mem::take(&mut self.news);
        let was = self.state.fields.clone();
        let Pane { board, fields, .. } = &mut self.state;
        if let Some(board) = board {
            let wanted = board.wanted();
            let made =
                wanted.iter().map(|wanted| wanted.item.made_row().cloned().unwrap_or_default());
            let made = made.collect();
            update.frame = Some(board.frame(fields, wanted, made));
            update.focus = Some(board.focus().unwrap_or_default().to_string());
        }
        update.fields = Some(fields.clone());
        let focus = self.state.focus().map(str::to_string);
        self.tell_changed(&was, focus.as_deref());
        Some(update)
    }

    fn time_handled(&mut self, key: HandledKey) {
        if self.handled_key.is_none_or(|first| key.came < first.came) {
            self.handled_key = Some(key);
        }
    }

    /// The first to come of the keys that were handled since this was last asked. One update can
    /// say that it handled many, and the first waited longest.
    pub fn handled_key(&mut self) -> Option<HandledKey> {
        self.handled_key.take()
    }

    /// The names in the program's messages that Zeno has not known since this was last asked.
    pub fn unknown_names(&self) -> impl Iterator<Item = String> + use<> {
        self.unknown.take().into_iter()
    }

    /// Ends the run. Gives the fields and the focus for the next one, and how the calls ended.
    pub fn end(mut self, why: &str) -> (JsonMap, Option<String>, Vec<Answer>) {
        for source in self.state.sources.values() {
            if let Source::Asked(list) = source {
                list.end(why);
            }
        }
        let mut answers = std::mem::take(&mut self.news.answers);
        let unheard = self.waiting.calls().map(|id| (id, CallEnd::Refused(why.to_string())));
        let heard = self.calls.values().map(|(id, _)| (*id, CallEnd::Unknown(why.to_string())));
        answers.extend(unheard.chain(heard).map(|(id, end)| Answer { id, end }));
        let focus = self.state.focus().map(str::to_string).or(self.saved_focus);
        (self.state.fields, focus, answers)
    }
}

/// The types of a field that can hold an item's key.
const KEYS: &[ParamType] = &[ParamType::String, ParamType::Int, ParamType::File];

/// What lists held before an update, each once.
type KeptLists = Vec<(Arc<MemoryList>, Kept)>;

/// Remembers what `list` holds, unless that was done before.
fn keep(kept: &mut KeptLists, list: &Arc<MemoryList>) {
    if !kept.iter().any(|(each, _)| Arc::ptr_eq(each, list)) {
        kept.push((Arc::clone(list), list.kept()));
    }
}

const NO_ROWS: &str = "the pane is a shell, so it has no `pieces`, `items`, `focus` or `act`";

impl Pane {
    fn focus(&self) -> Option<&str> {
        self.board.as_ref().and_then(Board::focus)
    }

    /// The piece that has the keys, and whether it is an input, as an input can take the id of a list.
    fn takes_keys(&self) -> Option<(String, bool)> {
        let board = self.board.as_ref()?;
        Some((board.focus()?.to_string(), board.is_input_focused()))
    }

    /// Moves the lists to what the fields say.
    fn settle(&mut self) {
        if let Some(board) = &mut self.board {
            board.settle(&mut self.fields);
        }
    }

    fn check_all_there(&self, program: &Program) -> Result<(), String> {
        if let Some(field) = program.declaration.missing(&self.fields) {
            return Err(format!(
                "`fields.{field}` is missing: set it in the first update, or give the field a \
                 `default` or `optional = true` in the type's file"
            ));
        }
        Ok(())
    }

    /// The list that Zeno keeps the items of under this name.
    fn kept_list(&self, name: &str) -> Result<Arc<MemoryList>, String> {
        match self.sources.get(name) {
            Some(Source::Kept(list)) => Ok(Arc::clone(list)),
            Some(Source::Asked(_)) => Err(format!("the list of `{name}` has `asks`")),
            None => Err(format!("no list has the source `{name}`")),
        }
    }
}

impl Program {
    /// Why no piece can be bound to the field with this name, when none can.
    fn no_field(&self, name: &str, kinds: &[ParamType]) -> Option<String> {
        let field = match self.declaration.field(name) {
            Ok(field) => field,
            Err(wrong) => return Some(wrong),
        };
        let fits = kinds.contains(&field.kind) && !field.repeatable;
        let kinds = kinds.iter().map(|kind| format!("`{}`", kind.as_str())).collect::<Vec<_>>();
        (!fits).then(|| format!("the field `{name}` has to be of type {}", kinds.join(", ")))
    }
}

fn open_message(program: &Program, opening: &Opening, fields: &JsonMap) -> JsonMap {
    let Opening { pane, machine, args, focus, size, on_screen, .. } = opening;
    let mut open = JsonMap::from_iter([
        ("contract".to_string(), Json::from(CONTRACT)),
        ("pane".to_string(), pane.as_str().into()),
        ("pane_type".to_string(), program.pane_type.as_str().into()),
        (
            "machine".to_string(),
            json!({ "daemon": machine.daemon, "name": machine.name, "home": machine.home }),
        ),
        ("args".to_string(), args.clone().into()),
        ("fields".to_string(), fields.clone().into()),
        ("on_screen".to_string(), (*on_screen).into()),
    ]);
    if let Some(focus) = focus {
        open.insert("focus".to_string(), focus.as_str().into());
    }
    if let Some(size) = size {
        open.insert("size".to_string(), size_json(*size));
    }
    open
}

#[cfg(test)]
mod tests;
