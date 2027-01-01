//! The pieces of one pane and the places in its lists.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value as Json;
use zeno_core::file_ref::FileRef;
use zeno_core::input::KeyEvent;

use crate::JsonMap;
use crate::bindings::{self, Bindings, Bound, Edit};
use crate::frame::{Cursor, Frame, FrameRow, Listed, Part, Size, shared_out};
use crate::layout::{Clusters, Under, first_shown, printed_bytes};
use crate::piece::{Input, List, Piece};
use crate::row::{Row, Span};
use crate::source::{Asked, From, Item, Key, ListSource, Shown, State};
use crate::text::Caret;

/// What a pane of rows holds between two handlers. Copying it is cheap, and putting a copy back
/// undoes everything but what the type's own lists hold (`MemoryList::kept`).
#[derive(Debug, Clone)]
pub struct Board {
    pieces: Arc<Vec<Piece>>,
    /// By the id of the list.
    places: BTreeMap<String, Place>,
    /// By the id of the input, or of the list whose filter it is in.
    carets: BTreeMap<String, Caret>,
    focus: Option<String>,
    /// The keys go to the filter of the list that has them.
    filtering: bool,
    size: Size,
    clusters: Clusters,
}

/// Where one list is.
#[derive(Debug, Clone, Default)]
struct Place {
    /// Another source is another list, wherever this one was.
    source: Option<Arc<dyn ListSource>>,
    /// The position of the item that the list's field names.
    at: Option<usize>,
    /// The position of the first item on screen.
    top: usize,
    /// Where a command moved the list, until the source has the item that is there.
    moving: Option<Target>,
    /// The moves that were made while the source loads. They start from an item, and which one that
    /// is shows once it has loaded.
    kept: Vec<Move>,
    /// The field that holds its place, as the list last left it: `selected`, or else `top`.
    seen: Option<Key>,
    /// `top` as the list last left it, when the list has `selected` too.
    seen_top: Option<Key>,
    /// The list shows its filter in a row of its own.
    shows_filter: bool,
    /// The source has still to say where a move or a filter takes the list.
    is_moving: bool,
}

/// The most moves that wait for one list to load, which is half a minute of a key held down.
const MOST_KEPT: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Index(usize),
    End,
}

/// What a person does in a pane of rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowsInput {
    /// A key that was pressed, or repeats.
    Key(KeyEvent),
    /// Text that no single key gave, such as what an input method composed.
    Text(String),
    Paste(String),
    /// A click on what [`Frame::under`] says is there.
    Click(Under),
    /// The wheel turned over a piece by so many rows, up when they are negative.
    Wheel {
        piece: String,
        rows: isize,
    },
    /// Move a list to the item at this position among those its filter leaves. The keys stay where
    /// they are.
    Reveal {
        list: String,
        index: usize,
    },
    Drop(Dropped),
}

/// Files that were dropped on a pane, and what was under the pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    pub files: Vec<FileRef>,
    /// The id of the list there.
    pub list: Option<String>,
    /// The item there, as the person saw it.
    pub item: Option<Item>,
}

/// What is left to do after an input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing, and nothing changed.
    Ignored,
    /// A list may have moved or an input may have changed, which the fields say. A round follows.
    Done,
    /// The type's function for this key is to run.
    Run { chord: String },
    /// The `submit` of the input with this id is to run.
    Submit { id: String, text: String },
    /// The `cancel` of the input with this id is to run.
    Cancel { id: String },
    /// The type is to hear of these files.
    Drop(Dropped),
}

/// An item on screen that needs a row.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    /// The id of its list.
    pub list: String,
    pub item: Item,
    pub selected: bool,
}

/// What a key that every list has does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Move(Move),
    /// To the next piece that takes keys, or the one before.
    PassKeys(isize),
    Filter,
    ClearFilter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Move {
    By(isize),
    /// So many halves of what the list shows.
    Pages(isize),
    Top,
    Bottom,
}

impl Move {
    /// Each with its command, and the keys that do it when the type says nothing.
    pub(crate) const ALL: [(Move, &str, &[&str]); 8] = [
        (Move::By(1), "down", &["down", "j"]),
        (Move::By(-1), "up", &["up", "k"]),
        (Move::Top, "top", &["g", "home"]),
        (Move::Bottom, "bottom", &["G", "end"]),
        (Move::Pages(2), "page_down", &["pagedown"]),
        (Move::Pages(-2), "page_up", &["pageup"]),
        (Move::Pages(1), "half_page_down", &["ctrl+d"]),
        (Move::Pages(-1), "half_page_up", &["ctrl+u"]),
    ];
}

/// Refuses a command that no list has. Which lists there are is known once the type has drawn.
pub fn check_command(command: &str) -> Result<(), String> {
    read_command(command).map(drop)
}

fn read_command(command: &str) -> Result<(Option<&str>, Move), String> {
    let (id, verb) = match command.split_once('.') {
        Some((id, verb)) => (Some(id), verb),
        None => (None, command),
    };
    let found = Move::ALL.iter().find(|(_, name, _)| *name == verb);
    let step = found.map(|(step, ..)| *step).ok_or_else(|| {
        let known = Move::ALL.map(|(_, name, _)| name).join(", ");
        format!("a list has no command `{verb}`, only {known}")
    })?;
    Ok((id, step))
}

impl Board {
    pub fn new(size: Size, clusters: Clusters) -> Board {
        Board {
            pieces: Arc::default(),
            places: BTreeMap::new(),
            carets: BTreeMap::new(),
            focus: None,
            filtering: false,
            size,
            clusters,
        }
    }

    /// The pane has a new size. [`Board::settle`] fits the lists to it.
    pub fn resize(&mut self, size: Size) {
        self.size = size;
    }

    /// The id of the piece that has the keys.
    pub fn focus(&self) -> Option<&str> {
        self.focus.as_deref()
    }

    pub fn set_focus(&mut self, id: &str) -> Result<(), String> {
        if !self.pieces.iter().any(|piece| piece.id() == Some(id)) {
            return Err(format!("there is no list or input `{id}`"));
        }
        self.give_keys(id);
        Ok(())
    }

    /// Lets the next [`Board::set_pieces`] choose who has the keys.
    pub fn clear_focus(&mut self) {
        self.focus = None;
        self.filtering = false;
    }

    fn give_keys(&mut self, id: &str) {
        if self.focus.as_deref() != Some(id) {
            self.focus = Some(id.to_string());
            self.filtering = false;
        }
    }

    /// Whether what a person types goes into a text: an input's, or the filter of a list.
    pub fn takes_text(&self) -> bool {
        self.editor().is_some()
    }

    /// Has every list read again what its items were made from.
    pub fn reload(&self) {
        for piece in self.pieces.iter() {
            if let Piece::List(list) = piece {
                list.source.reload();
            }
        }
    }

    /// Takes what the type drew. A list that was there before keeps its place, and the piece with
    /// the keys keeps them while it is there. An error changes nothing.
    pub fn set_pieces(&mut self, pieces: Vec<Piece>) -> Result<(), String> {
        let ids: Vec<&str> = pieces.iter().filter_map(Piece::id).collect();
        for (at, id) in ids.iter().enumerate() {
            if id.is_empty() || id.contains('.') {
                return Err(format!("`{id}` cannot be the id of a piece"));
            }
            if ids[..at].contains(id) {
                return Err(format!("two pieces have the id `{id}`"));
            }
        }
        if let Some(list) = pieces.iter().find_map(Piece::wraps_columns) {
            return Err(format!("the list `{list}` has `columns`, whose rows do not `wrap`"));
        }
        if !self.focus.as_deref().is_some_and(|focus| ids.contains(&focus)) {
            let list = pieces.iter().find(|piece| matches!(piece, Piece::List(_)));
            let first = list.and_then(Piece::id).or(ids.first().copied());
            self.focus = first.map(str::to_string);
            self.filtering = false;
        }
        self.places.retain(|id, _| ids.contains(&id.as_str()));
        self.carets.retain(|id, _| ids.contains(&id.as_str()));
        self.pieces = Arc::new(pieces);
        Ok(())
    }

    /// Moves each list to what its fields say, or sets the field when no item is what it says.
    /// A list whose source has not finished leaves its fields alone. Settling twice is settling
    /// once.
    pub fn settle(&mut self, fields: &mut JsonMap) {
        let pieces = Arc::clone(&self.pieces);
        for (piece, height) in pieces.iter().zip(self.heights()) {
            if let Piece::List(list) = piece {
                let shows_filter = self.shows_filter(list, fields);
                let place = self.places.entry(list.id.clone()).or_default();
                place.shows_filter = shows_filter;
                place.settle(list, height, fields);
            }
        }
    }

    /// Whether a list has still to hear where a move or a filter takes it. Until then its field
    /// names an item that the person has left.
    pub fn is_moving(&self) -> bool {
        self.places.values().any(|place| place.is_moving)
    }

    /// Leaves each list where its field says it is, whatever move it still had to make.
    pub fn drop_moves(&mut self) {
        for place in self.places.values_mut() {
            place.moving = None;
            place.kept.clear();
            place.is_moving = false;
        }
    }

    /// Whether a list has a row for its filter: while it is edited and while it hides items. Not
    /// when an input of the type's shows it already.
    fn shows_filter(&self, list: &List, fields: &JsonMap) -> bool {
        let Some(field) = &list.filter else { return false };
        let edited = self.filtering && self.focus.as_ref() == Some(&list.id);
        (edited || !text_in(fields, field).is_empty()) && self.input_for(field).is_none()
    }

    /// The input of the type's that edits `field`.
    fn input_for(&self, field: &str) -> Option<&Input> {
        self.pieces.iter().find_map(|piece| match piece {
            Piece::Input(input) if input.field == field => Some(input),
            _ => None,
        })
    }

    /// Whether [`Board::command`] knows a command, whatever list it is for.
    pub fn is_command(command: &str) -> bool {
        let verb = command.split_once('.').map_or(command, |(_, verb)| verb);
        Move::ALL.iter().any(|(_, name, _)| *name == verb)
    }

    /// Runs a command: `down` for the list that has the keys, `files.down` for a list by its id.
    pub fn command(&mut self, command: &str, fields: &mut JsonMap) -> Result<(), String> {
        let (id, step) = read_command(command)?;
        self.go(id, step, fields)
    }

    /// Moves the list `id`, or the one that has the keys, or else the first.
    fn go(&mut self, id: Option<&str>, step: Move, fields: &mut JsonMap) -> Result<(), String> {
        let pieces = Arc::clone(&self.pieces);
        let heights = self.heights();
        let mut lists = pieces.iter().zip(heights).filter_map(|(piece, height)| match piece {
            Piece::List(list) => Some((list, height)),
            Piece::Line(_) | Piece::Input(_) => None,
        });
        let wanted = id.or(self.focus.as_deref());
        let found = lists.clone().find(|(list, _)| Some(list.id.as_str()) == wanted);
        let found = if id.is_some() { found } else { found.or_else(|| lists.next()) };
        let Some((list, height)) = found else {
            return Err(match id {
                Some(id) => format!("there is no list `{id}`"),
                None => "there is no list".to_string(),
            });
        };
        let place = self.places.entry(list.id.clone()).or_default();
        place.go(list, step, height, fields);
        place.settle(list, height, fields);
        Ok(())
    }

    /// Scrolls the list `id`. What it has selected stays, while that is on screen.
    fn wheel(&mut self, id: &str, rows: isize, fields: &mut JsonMap) -> Outcome {
        self.with_place(id, fields, |place, list, height, fields| {
            place.scroll_by(list, rows, height, fields);
        })
    }

    fn reveal(&mut self, id: &str, index: usize, fields: &mut JsonMap) -> Outcome {
        self.with_place(id, fields, |place, list, height, fields| {
            let height = place.rows_for_items(list, height);
            let furthest = list.furthest(list.source.shown().page.matching, height);
            place.go_to(list, Target::Index(index), furthest, fields);
        })
    }

    /// Moves the list `id` in some way.
    fn with_place(
        &mut self,
        id: &str,
        fields: &mut JsonMap,
        go: impl FnOnce(&mut Place, &List, usize, &mut JsonMap),
    ) -> Outcome {
        let pieces = Arc::clone(&self.pieces);
        let list = pieces.iter().zip(self.heights()).find_map(|(piece, height)| match piece {
            Piece::List(list) if list.id == id => Some((list, height)),
            _ => None,
        });
        let Some((list, height)) = list else { return Outcome::Ignored };
        let place = self.places.entry(list.id.clone()).or_default();
        go(place, list, height, fields);
        place.settle(list, height, fields);
        Outcome::Done
    }

    fn click(&mut self, under: &Under, fields: &mut JsonMap) -> Outcome {
        let pieces = Arc::clone(&self.pieces);
        let clicked = pieces.iter().find(|piece| piece.id() == Some(&under.piece));
        match clicked {
            None | Some(Piece::Line(_)) => return Outcome::Ignored,
            Some(Piece::Input(input)) => {
                let at_byte = under.at_byte.unwrap_or(usize::MAX);
                let at_byte = at_byte.saturating_sub(printed_bytes(&input.prompt));
                let caret = self.carets.entry(input.id.clone()).or_default();
                caret.put(text_in(fields, &input.field), at_byte, self.clusters);
            }
            Some(Piece::List(list)) => {
                if let (Some(field), Some(key)) = (&list.selected, &under.item) {
                    list.unfollow(fields);
                    keep_key(fields, field, Some(key));
                }
            }
        }
        self.give_keys(&under.piece);
        Outcome::Done
    }

    /// Does what an input does here, and says what the type's code has to do. What the type binds a
    /// key to goes before the keys that every list has. An error is one of the type: it bound a key
    /// to a command that does not exist.
    pub fn input(
        &mut self,
        input: RowsInput,
        bindings: &Bindings,
        fields: &mut JsonMap,
    ) -> Result<Outcome, String> {
        match input {
            RowsInput::Key(key) => self.key(&key, bindings, fields),
            RowsInput::Text(text) | RowsInput::Paste(text) => Ok(match self.editor() {
                Some(input) => self.insert(&input, &text, fields),
                None => Outcome::Ignored,
            }),
            RowsInput::Click(under) => Ok(self.click(&under, fields)),
            RowsInput::Wheel { piece, rows } => Ok(self.wheel(&piece, rows, fields)),
            RowsInput::Reveal { list, index } => Ok(self.reveal(&list, index, fields)),
            RowsInput::Drop(dropped) => Ok(Outcome::Drop(dropped)),
        }
    }

    fn key(
        &mut self,
        key: &KeyEvent,
        bindings: &Bindings,
        fields: &mut JsonMap,
    ) -> Result<Outcome, String> {
        let editor = self.editor();
        if let Some(input) = &editor {
            if let Some(text) = bindings::typed(key) {
                return Ok(self.insert(input, text, fields));
            }
            if let Some(edit) = bindings::of_inputs(key) {
                return Ok(self.edit(input, edit, fields));
            }
        }
        match bindings.find(key) {
            Some((chord, Bound::Function)) => {
                return Ok(Outcome::Run { chord: chord.to_string() });
            }
            Some((_, Bound::Command(command))) => {
                self.command(command, fields)?;
                return Ok(Outcome::Done);
            }
            None => {}
        }
        if let Some((input, edit)) = editor.zip(bindings::of_inputs_unbound(key)) {
            return Ok(self.edit(&input, edit, fields));
        }
        Ok(match bindings::of_lists(key) {
            Some(Step::Move(step)) if self.go(None, step, fields).is_ok() => Outcome::Done,
            Some(Step::PassKeys(by)) => self.pass_keys(by),
            Some(Step::Filter) => self.start_filter(),
            Some(Step::ClearFilter) => self.clear_filter(fields),
            Some(Step::Move(_)) | None => Outcome::Ignored,
        })
    }

    /// What text goes into: the input that has the keys, or the filter of the list that does.
    fn editor(&self) -> Option<Input> {
        let list = match self.focused()? {
            Piece::Input(input) => return Some(input.clone()),
            Piece::List(list) if self.filtering => list,
            Piece::List(_) | Piece::Line(_) => return None,
        };
        Some(filter_input(list, list.filter.as_ref()?))
    }

    fn focused(&self) -> Option<&Piece> {
        let focus = self.focus.as_deref()?;
        self.pieces.iter().find(|piece| piece.id() == Some(focus))
    }

    fn insert(&mut self, input: &Input, text: &str, fields: &mut JsonMap) -> Outcome {
        let caret = self.carets.entry(input.id.clone()).or_default();
        let text = caret.insert(text_in(fields, &input.field), text);
        fields.insert(input.field.clone(), text.into());
        Outcome::Done
    }

    fn edit(&mut self, input: &Input, edit: Edit, fields: &mut JsonMap) -> Outcome {
        let text = text_in(fields, &input.field);
        match edit {
            Edit::Submit if self.filtering => self.filtering = false,
            Edit::Submit => {
                return Outcome::Submit { id: input.id.clone(), text: text.to_string() };
            }
            Edit::Cancel if self.filtering => {
                self.filtering = false;
                fields.insert(input.field.clone(), "".into());
            }
            Edit::Cancel => return Outcome::Cancel { id: input.id.clone() },
            Edit::Go(to) => {
                let caret = self.carets.entry(input.id.clone()).or_default();
                caret.go(text, to, self.clusters);
            }
            Edit::Delete(to) => {
                let caret = self.carets.entry(input.id.clone()).or_default();
                let left = caret.delete(text, to, self.clusters);
                if left == text {
                    return Outcome::Ignored;
                }
                fields.insert(input.field.clone(), left.into());
            }
        }
        Outcome::Done
    }

    /// Gives the keys to the filter of the list that has them.
    fn start_filter(&mut self) -> Outcome {
        let Some(Piece::List(list)) = self.focused() else { return Outcome::Ignored };
        let Some(field) = &list.filter else { return Outcome::Ignored };
        match self.input_for(field).map(|input| input.id.clone()) {
            Some(input) => self.give_keys(&input),
            None => self.filtering = true,
        }
        Outcome::Done
    }

    fn clear_filter(&self, fields: &mut JsonMap) -> Outcome {
        let Some(Piece::List(List { filter: Some(field), .. })) = self.focused() else {
            return Outcome::Ignored;
        };
        if text_in(fields, field).is_empty() {
            return Outcome::Ignored;
        }
        fields.insert(field.clone(), "".into());
        Outcome::Done
    }

    /// Gives the keys to the next piece that can have them, round and round.
    fn pass_keys(&mut self, by: isize) -> Outcome {
        let ids: Vec<&str> = self.pieces.iter().filter_map(Piece::id).collect();
        let Some(at) = ids.iter().position(|id| Some(*id) == self.focus.as_deref()) else {
            return Outcome::Ignored;
        };
        let next = if by > 0 { at + 1 } else { at + ids.len() - 1 } % ids.len();
        if next == at {
            return Outcome::Ignored;
        }
        let next = ids[next].to_string();
        self.give_keys(&next);
        Outcome::Done
    }

    /// The items on screen, each of which needs a row for [`Board::frame`].
    pub fn wanted(&self) -> Vec<Wanted> {
        let mut wanted = Vec::new();
        for (piece, height) in self.pieces.iter().zip(self.heights()) {
            let Piece::List(list) = piece else { continue };
            let Some(place) = self.places.get(&list.id) else { continue };
            let shown = list.source.shown();
            wanted.extend(place.on_screen(list, &shown, height).iter().map(|item| Wanted {
                list: list.id.clone(),
                selected: list.selected.is_some() && place.seen.as_ref() == Some(&item.key()),
                item: item.clone(),
            }));
        }
        wanted
    }

    /// Puts the pane together. `made` has a row for each of `wanted`, in its order.
    pub fn frame(&mut self, fields: &JsonMap, wanted: Vec<Wanted>, made: Vec<Row>) -> Frame {
        let mut frame = Frame::default();
        let mut made = wanted.into_iter().zip(made).peekable();
        let pieces = Arc::clone(&self.pieces);
        for (piece, height) in pieces.iter().zip(self.heights()) {
            let part = match piece {
                Piece::Line(row) => row.clone().into(),
                Piece::Input(input) => {
                    if self.focus.as_ref() == Some(&input.id) {
                        frame.cursor = Some(self.cursor(frame.parts.len(), input, fields));
                    }
                    Part { id: Some(input.id.clone()), ..Part::from(input.row(fields)) }
                }
                Piece::List(list) => {
                    let mut rows = Vec::with_capacity(height);
                    while let Some((wanted, row)) = made.next_if(|(item, _)| item.list == list.id) {
                        let item = Some(wanted.item.key());
                        rows.push(FrameRow { row, selected: wanted.selected, item });
                    }
                    let place = self.places.get_mut(&list.id);
                    if let Some(place) = place.filter(|_| list.wrap) {
                        let height = place.rows_for_items(list, height);
                        place.top +=
                            first_shown(&rows, true, height, self.size.cols, self.clusters);
                    }
                    let part = self.list_part(list, rows, fields);
                    if self.filtering && self.focus == part.id && !part.foot.is_empty() {
                        let input = filter_input(list, list.filter.as_deref().unwrap_or_default());
                        let cursor = self.cursor(frame.parts.len(), &input, fields);
                        frame.cursor = Some(Cursor { in_foot: true, ..cursor });
                    }
                    part
                }
            };
            frame.parts.push(part);
        }
        frame
    }

    fn list_part(&self, list: &List, mut rows: Vec<FrameRow>, fields: &JsonMap) -> Part {
        let mut foot = Vec::new();
        match said_in(list) {
            Some(said) if rows.is_empty() => rows.push(Row::dim(said).into()),
            Some(said) if list.is_cut_off() => foot.push(Row::dim(said)),
            Some(_) | None => {}
        }
        if self.places.get(&list.id).is_some_and(|place| place.shows_filter)
            && let Some(field) = &list.filter
        {
            foot.push(filter_input(list, field).row(fields));
        }
        let listed = Listed {
            source: Arc::clone(&list.source),
            wrap: list.wrap,
            columns: Arc::clone(&list.columns),
        };
        let height = Piece::List(list.clone()).height();
        Part { id: Some(list.id.clone()), height, rows, listed: Some(listed), foot }
    }

    /// Where the cursor is in the row of an input.
    fn cursor(&self, part: usize, input: &Input, fields: &JsonMap) -> Cursor {
        let text = text_in(fields, &input.field);
        let at = self.carets.get(&input.id).map_or(text.len(), |caret| caret.at_byte(text));
        let prompt_bytes = printed_bytes(&input.prompt);
        let at_byte = prompt_bytes + printed_bytes(&[Span::plain(&text[..at])]);
        Cursor { part, in_foot: false, at_byte, prompt_bytes }
    }

    /// How many rows each piece has.
    fn heights(&self) -> Vec<usize> {
        shared_out(self.pieces.iter().map(Piece::height), self.size.rows)
    }
}

fn text_in<'a>(fields: &'a JsonMap, field: &str) -> &'a str {
    fields.get(field).and_then(Json::as_str).unwrap_or_default()
}

/// The filter of a list, as an input of its own.
fn filter_input(list: &List, field: &str) -> Input {
    Input { id: list.id.clone(), field: field.to_string(), prompt: vec![Span::plain("/")] }
}

/// What a list says for itself, in place of its items or below them.
fn said_in(list: &List) -> Option<String> {
    match &list.source.shown().state {
        State::NotConnected(machine) => Some(format!("{machine} is not connected")),
        State::Failed(why) => Some(why.clone()),
        State::Loading => Some("Loading".to_string()),
        State::Ready => list.empty.clone(),
    }
}

impl Place {
    /// Moves the list, once its source has the item it moves to.
    fn go(&mut self, list: &List, step: Move, height: usize, fields: &mut JsonMap) {
        let shown = list.source.shown();
        if shown.state == State::Loading {
            if self.kept.len() < MOST_KEPT {
                self.kept.push(step);
            }
            return;
        }
        let height = self.rows_for_items(list, height);
        let matching = shown.page.matching;
        let furthest = list.furthest(matching, height);
        let at = match self.moving {
            Some(Target::Index(index)) => index,
            Some(Target::End) => furthest,
            None => self.at.unwrap_or(0),
        };
        let by = |rows: isize| Target::Index(at.saturating_add_signed(rows).min(furthest));
        let half = isize::try_from((height / 2).max(1)).unwrap_or(1);
        let target = match step {
            Move::By(rows) => by(rows),
            Move::Pages(halves) => by(halves * half),
            Move::Top => Target::Index(0),
            Move::Bottom => Target::End,
        };
        if step == Move::Bottom {
            if let Some(follow) = &list.follow {
                fields.insert(follow.clone(), true.into());
            }
            self.moving = Some(target);
        } else {
            self.go_to(list, target, furthest, fields);
        }
    }

    /// Moves the list to a place, and stops holding it at its end unless that is there.
    fn go_to(&mut self, list: &List, target: Target, furthest: usize, fields: &mut JsonMap) {
        if target != Target::Index(furthest) {
            list.unfollow(fields);
        }
        self.moving = Some(target);
    }

    fn scroll_by(&mut self, list: &List, rows: isize, height: usize, fields: &mut JsonMap) {
        if list.selected.is_none() {
            return self.go(list, Move::By(rows), height, fields);
        }
        let height = self.rows_for_items(list, height).max(1);
        let matching = list.source.shown().page.matching;
        self.top = self.top.saturating_add_signed(rows).min(matching.saturating_sub(height));
        let furthest = matching.saturating_sub(1);
        let was = self.at.unwrap_or(0);
        let at = was.clamp(self.top, self.top + height - 1).min(furthest);
        if at != furthest {
            list.unfollow(fields);
        }
        if at != was {
            self.moving = Some(Target::Index(at));
        }
    }

    /// How many of a list's rows are left for its items by what is below them.
    fn rows_for_items(&self, list: &List, height: usize) -> usize {
        height.saturating_sub(usize::from(self.shows_filter) + usize::from(list.is_cut_off()))
    }

    fn settle(&mut self, list: &List, height: usize, fields: &mut JsonMap) {
        if !self.source.as_ref().is_some_and(|source| Arc::ptr_eq(source, &list.source)) {
            let source = Some(Arc::clone(&list.source));
            *self = Place { source, shows_filter: self.shows_filter, ..Place::default() };
        }
        self.is_moving = false;
        let whole_height = height;
        let height = self.rows_for_items(list, height);
        let field = list.selected.as_ref().or(list.top.as_ref());
        let key = field.and_then(|field| fields.get(field)).and_then(Key::from_json);
        let same = self.seen == key;
        if !same {
            // The type set the field, which goes before a move that has not ended.
            self.moving = None;
            self.kept.clear();
            self.seen.clone_from(&key);
        }
        if list.follow.as_ref().and_then(|name| fields.get(name)) == Some(&Json::Bool(true)) {
            self.moving = Some(Target::End);
        }
        let filter = list.filter.as_ref().and_then(|name| fields.get(name)).and_then(Json::as_str);
        let count = height.saturating_mul(3).clamp(1, Asked::MOST);
        // Asked again when the item turns out to be outside what the first ask gave.
        for _ in 0..3 {
            let around = |index: usize| From::Index(index.saturating_sub(count / 2));
            let from = match (self.moving, &key) {
                (Some(Target::Index(index)), _) => around(index),
                (Some(Target::End), _) => From::End,
                (None, Some(key)) => From::Around(key.clone()),
                (None, None) if field.is_some() => From::Index(0),
                (None, None) => around(self.at.unwrap_or(0)),
            };
            let filter = filter.unwrap_or_default().to_string();
            let asked = Asked { filter, from, count, ..Asked::default() };
            list.source.ask(asked.clone());
            let shown = list.source.shown();
            let page = &shown.page;
            let same_items = shown.asked.filter == asked.filter;
            // The item that a move goes to is most often among those on and around the screen, and
            // then the move need not wait for the machine the list is on.
            let target = self.moving.map(|target| match target {
                Target::Index(index) => index,
                Target::End => page.matching.saturating_sub(1),
            });
            let has_target = target.is_some_and(|index| page.item(index).is_some());
            let answers = shown.asked == asked || (same_items && has_target);
            if !answers || shown.state != State::Ready {
                let will_answer = match shown.state {
                    State::Ready => true,
                    State::Loading => page.total > 0,
                    State::NotConnected(_) | State::Failed(_) => {
                        self.kept.clear();
                        false
                    }
                };
                self.is_moving = !self.kept.is_empty()
                    || (will_answer && (self.moving.is_some() || !same_items));
                return;
            }
            let furthest = list.furthest(page.matching, height);
            let index = match (self.moving, page.at, &key) {
                (Some(Target::Index(index)), ..) => index,
                (Some(Target::End), ..) => furthest,
                (None, Some(at), _) => {
                    if let (true, true, Some(was)) = (same, at.exact, self.at) {
                        // Items came or went above it, so it stays on its row of the screen.
                        self.top = (self.top + at.index).saturating_sub(was);
                    }
                    at.index
                }
                (None, None, None) if field.is_some() => 0,
                // Its item is gone, and another took the place.
                (None, None, _) => self.at.unwrap_or(0),
            };
            let index = index.min(furthest);
            let item = page.item(index);
            if item.is_none() && page.matching > 0 {
                self.moving = Some(Target::Index(index));
                continue;
            }
            self.moving = None;
            self.at = item.map(|_| index);
            let top_key = |fields: &JsonMap| {
                let named = list.top.as_ref().filter(|_| list.selected.is_some())?;
                fields.get(named).and_then(Key::from_json)
            };
            if let Some(top) = top_key(fields).filter(|top| self.seen_top.as_ref() != Some(top)) {
                let at = page.items.iter().position(|item| item.key() == top);
                self.top = at.map_or(self.top, |at| page.from + at);
            }
            self.scroll(list, index, height, page.matching);
            if let Some(field) = field {
                self.seen = item.map(Item::key);
                keep_key(fields, field, self.seen.as_ref());
            }
            if let (Some(_), Some(top)) = (&list.selected, &list.top) {
                self.seen_top = page.item(self.top).map(Item::key);
                keep_key(fields, top, self.seen_top.as_ref());
            }
            self.make_kept_moves(list, whole_height, fields);
            return;
        }
    }

    fn make_kept_moves(&mut self, list: &List, height: usize, fields: &mut JsonMap) {
        let kept = std::mem::take(&mut self.kept);
        if kept.is_empty() {
            return;
        }
        for step in kept {
            self.go(list, step, height, fields);
        }
        self.settle(list, height, fields);
    }

    fn scroll(&mut self, list: &List, index: usize, height: usize, matching: usize) {
        if list.selected.is_none() {
            self.top = index;
            return;
        }
        // A list that other pieces leave no row still has a place, as one with a single row has.
        let height = height.max(1);
        let highest = (index + 1).saturating_sub(height);
        self.top = self.top.clamp(highest, index).min(matching.saturating_sub(height));
    }

    /// The items that show, and as many again where they may take more than a row each and the
    /// first may have to make room for the selected one.
    fn on_screen<'a>(&self, list: &List, shown: &'a Shown, height: usize) -> &'a [Item] {
        let height = self.rows_for_items(list, height) * if list.wrap { 2 } else { 1 };
        let items = &shown.page.items;
        let from = self.top.saturating_sub(shown.page.from);
        let from = if from < items.len() { from } else { 0 };
        &items[from..items.len().min(from + height)]
    }
}

/// Sets a field that follows a list. One that already names the item is left as it is, since a
/// file's size may differ and mean nothing.
fn keep_key(fields: &mut JsonMap, field: &str, key: Option<&Key>) {
    match key {
        None => {
            fields.remove(field);
        }
        Some(key) if fields.get(field).and_then(Key::from_json).as_ref() == Some(key) => {}
        Some(key) => {
            fields.insert(field.to_string(), key.to_json());
        }
    }
}

impl List {
    /// The furthest position the list can be at. One that selects nothing stops once its last
    /// item is on screen.
    fn furthest(&self, matching: usize, height: usize) -> usize {
        let on_last = if self.selected.is_some() { 1 } else { height.max(1) };
        matching.saturating_sub(on_last)
    }

    /// Whether the last items there were show with a reason why there are no newer ones.
    fn is_cut_off(&self) -> bool {
        let shown = self.source.shown();
        let is_cut_off = matches!(shown.state, State::NotConnected(_) | State::Failed(_));
        is_cut_off && !shown.page.items.is_empty()
    }

    /// The list is no longer held at its end.
    fn unfollow(&self, fields: &mut JsonMap) {
        if let Some(follow) = &self.follow {
            fields.insert(follow.clone(), false.into());
        }
    }
}

impl Input {
    fn row(&self, fields: &JsonMap) -> Row {
        let mut spans = self.prompt.clone();
        spans.push(Span::plain(text_in(fields, &self.field)));
        Row { spans, ..Row::default() }
    }
}

#[cfg(test)]
mod tests;
