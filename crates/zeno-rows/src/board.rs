//! The pieces of one pane and the places in its lists.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value as Json;

use crate::JsonMap;
use crate::frame::{Cursor, Frame, FrameRow, Size};
use crate::piece::{Input, List, Piece};
use crate::row::{Row, Span};
use crate::source::{Asked, From, Item, Key, ListSource, Shown, State};

/// What a pane of rows holds between two handlers. Copying it is cheap, and putting a copy back
/// undoes everything but what the type's own lists hold (`MemoryList::kept`).
#[derive(Debug, Clone)]
pub struct Board {
    pieces: Arc<Vec<Piece>>,
    /// By the id of the list.
    places: BTreeMap<String, Place>,
    focus: Option<String>,
    size: Size,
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
    /// The field that holds its place, as the list last left it: `selected`, or else `top`.
    seen: Option<Key>,
    /// `top` as the list last left it, when the list has `selected` too.
    seen_top: Option<Key>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Index(usize),
    End,
}

/// What a person does in a pane of rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowsInput {
    Key(KeyPress),
    /// Text that no single key gave, such as what an input method composed.
    Text(String),
    Paste(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPress {
    /// As a keymap writes it: `j`, `ctrl+d`.
    pub chord: String,
    /// What the key types into an input, if anything.
    pub text: Option<String>,
}

/// What the type says of a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    No,
    /// It runs a function of the type.
    Function,
    /// It stands for a command, as [`Board::command`] takes it.
    Command(String),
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
}

/// An item on screen that needs a row.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    /// The id of its list.
    pub list: String,
    pub item: Item,
    pub selected: bool,
}

/// What a list does for a command, and the keys that do so when the type says nothing.
const COMMANDS: [(Move, &str, &[&str]); 8] = [
    (Move::By(1), "down", &["down", "j"]),
    (Move::By(-1), "up", &["up", "k"]),
    (Move::Top, "top", &["g", "home"]),
    (Move::Bottom, "bottom", &["G", "shift+g", "end"]),
    (Move::Pages(2), "page_down", &["pagedown"]),
    (Move::Pages(-2), "page_up", &["pageup"]),
    (Move::Pages(1), "half_page_down", &["ctrl+d"]),
    (Move::Pages(-1), "half_page_up", &["ctrl+u"]),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Move {
    By(isize),
    /// So many halves of what the list shows.
    Pages(isize),
    Top,
    Bottom,
}

impl Board {
    pub fn new(size: Size) -> Board {
        Board { pieces: Arc::default(), places: BTreeMap::new(), focus: None, size }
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
        self.focus = Some(id.to_string());
        Ok(())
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
        if !self.focus.as_deref().is_some_and(|focus| ids.contains(&focus)) {
            let list = pieces.iter().find(|piece| matches!(piece, Piece::List(_)));
            let first = list.and_then(Piece::id).or(ids.first().copied());
            self.focus = first.map(str::to_string);
        }
        self.places.retain(|id, _| ids.contains(&id.as_str()));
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
                self.places.entry(list.id.clone()).or_default().settle(list, height, fields);
            }
        }
    }

    /// Runs a command: `down` for the list that has the keys, `files.down` for a list by its id.
    pub fn command(&mut self, command: &str, fields: &mut JsonMap) -> Result<(), String> {
        let (id, verb) = match command.split_once('.') {
            Some((id, verb)) => (Some(id), verb),
            None => (None, command),
        };
        let Some((step, ..)) = COMMANDS.iter().find(|(_, name, _)| *name == verb) else {
            let known = COMMANDS.map(|(_, name, _)| name).join(", ");
            return Err(format!("a list has no command `{verb}`, only {known}"));
        };
        self.go(id, *step, fields)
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

    /// Does what an input does here, and says what the type's code has to do. `bound` says what
    /// the type binds a chord to, and goes before the keys that every list has. An error is one
    /// of the type: it bound a key to a command that does not exist.
    pub fn input(
        &mut self,
        input: RowsInput,
        bound: &dyn Fn(&str) -> Bound,
        fields: &mut JsonMap,
    ) -> Result<Outcome, String> {
        let press = match input {
            RowsInput::Key(press) => press,
            RowsInput::Text(text) | RowsInput::Paste(text) => {
                let Some(input) = self.focused_input() else { return Ok(Outcome::Ignored) };
                input.insert(&text, fields);
                return Ok(Outcome::Done);
            }
        };
        if let Some(outcome) = self.focused_input().and_then(|input| input.press(&press, fields)) {
            return Ok(outcome);
        }
        let step = match bound(&press.chord) {
            Bound::Function => return Ok(Outcome::Run { chord: press.chord }),
            Bound::Command(command) => {
                self.command(&command, fields)?;
                return Ok(Outcome::Done);
            }
            Bound::No => match press.chord.as_str() {
                "tab" => return Ok(self.pass_keys(1)),
                "shift+tab" => return Ok(self.pass_keys(-1)),
                chord => COMMANDS.iter().find(|(_, _, chords)| chords.contains(&chord)),
            },
        };
        let moved = step.is_some_and(|(step, ..)| self.go(None, *step, fields).is_ok());
        Ok(if moved { Outcome::Done } else { Outcome::Ignored })
    }

    fn focused_input(&self) -> Option<&Input> {
        let focus = self.focus.as_deref()?;
        self.pieces.iter().find_map(|piece| match piece {
            Piece::Input(input) if input.id == focus => Some(input),
            _ => None,
        })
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
        self.focus = Some(ids[next].to_string());
        Outcome::Done
    }

    /// The items on screen, each of which needs a row for [`Board::frame`].
    pub fn wanted(&self) -> Vec<Wanted> {
        let mut wanted = Vec::new();
        for (piece, height) in self.pieces.iter().zip(self.heights()) {
            let Piece::List(list) = piece else { continue };
            let Some(place) = self.places.get(&list.id) else { continue };
            let shown = list.source.shown();
            wanted.extend(place.on_screen(&shown, height).iter().map(|item| Wanted {
                list: list.id.clone(),
                selected: list.selected.is_some() && place.seen.as_ref() == Some(&item.key()),
                item: item.clone(),
            }));
        }
        wanted
    }

    /// Puts the pane together. `made` has a row for each of `wanted`, in its order.
    pub fn frame(&self, fields: &JsonMap, wanted: Vec<Wanted>, made: Vec<Row>) -> Frame {
        let mut frame = Frame::default();
        let mut made = wanted.into_iter().zip(made).peekable();
        for (piece, height) in self.pieces.iter().zip(self.heights()) {
            match piece {
                Piece::Line(_) | Piece::Input(_) if height == 0 => {}
                Piece::Line(row) => frame.rows.push(row.clone().into()),
                Piece::Input(input) => {
                    let row = input.row(fields);
                    if self.focus.as_ref() == Some(&input.id) {
                        let at_byte = row.spans.iter().map(|span| span.text.len()).sum();
                        frame.cursor = Some(Cursor { row: frame.rows.len(), at_byte });
                    }
                    frame.rows.push(row.into());
                }
                Piece::List(list) => {
                    let mut rows = Vec::with_capacity(height);
                    while let Some((wanted, row)) = made.next_if(|(item, _)| item.list == list.id) {
                        let item = Some((wanted.list, wanted.item.key()));
                        rows.push(FrameRow { row, selected: wanted.selected, item });
                    }
                    if let Some(said) = said_in(list, rows.is_empty()) {
                        rows.push(Row::dim(said).into());
                    }
                    rows.resize(height, FrameRow::default());
                    frame.rows.append(&mut rows);
                }
            }
        }
        frame
    }

    /// How many rows each piece has. The ones at the bottom have none when there is no room.
    fn heights(&self) -> Vec<usize> {
        let fixed = |piece: &Piece| match piece {
            Piece::Line(_) | Piece::Input(_) => Some(1),
            Piece::List(list) => list.height.map(usize::from),
        };
        let mut left = usize::from(self.size.rows);
        let taken: usize = self.pieces.iter().filter_map(fixed).sum();
        let sharing = self.pieces.iter().filter(|piece| fixed(piece).is_none()).count();
        let to_share = left.saturating_sub(taken);
        let mut shared = 0;
        let heights = self.pieces.iter().map(|piece| {
            let wants = fixed(piece).unwrap_or_else(|| {
                shared += 1;
                to_share / sharing + usize::from(shared <= to_share % sharing)
            });
            let gets = wants.min(left);
            left -= gets;
            gets
        });
        heights.collect()
    }
}

/// What a list says for itself, on a row after its items.
fn said_in(list: &List, no_items: bool) -> Option<String> {
    match &list.source.shown().state {
        State::NotConnected(machine) => Some(format!("{machine} is not connected")),
        State::Failed(why) => Some(why.clone()),
        State::Loading if no_items => Some("Loading".to_string()),
        State::Ready if no_items => list.empty.clone(),
        State::Loading | State::Ready => None,
    }
}

impl Place {
    /// Moves the list, once its source has the item it moves to.
    fn go(&mut self, list: &List, step: Move, height: usize, fields: &mut JsonMap) {
        let matching = list.source.shown().page.matching;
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
        if let Some(follow) = &list.follow {
            let followed = fields.get(follow) == Some(&Json::Bool(true));
            let follows = step == Move::Bottom || followed && target == Target::Index(furthest);
            fields.insert(follow.clone(), follows.into());
        }
        self.moving = Some(target);
    }

    fn settle(&mut self, list: &List, height: usize, fields: &mut JsonMap) {
        if !self.source.as_ref().is_some_and(|source| Arc::ptr_eq(source, &list.source)) {
            *self = Place { source: Some(Arc::clone(&list.source)), ..Place::default() };
        }
        let field = list.selected.as_ref().or(list.top.as_ref());
        let key = field.and_then(|field| fields.get(field)).and_then(Key::from_json);
        let same = self.seen == key;
        if !same {
            // The type set the field, which goes before a move that has not ended.
            self.moving = None;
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
            let asked = Asked { filter: filter.unwrap_or_default().to_string(), from, count };
            list.source.ask(asked.clone());
            let shown = list.source.shown();
            if shown.asked != asked || shown.state != State::Ready {
                return;
            }
            let page = &shown.page;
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
            return;
        }
    }

    fn scroll(&mut self, list: &List, index: usize, height: usize, matching: usize) {
        if list.selected.is_none() {
            self.top = index;
            return;
        }
        let highest = (index + 1).saturating_sub(height);
        self.top = self.top.clamp(highest, index).min(matching.saturating_sub(height));
    }

    fn on_screen<'a>(&self, shown: &'a Shown, height: usize) -> &'a [Item] {
        // A machine that is away leaves its items, and the row below them says so.
        let height = match shown.state {
            State::NotConnected(_) | State::Failed(_) => height.saturating_sub(1),
            State::Loading | State::Ready => height,
        };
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
}

impl Input {
    fn text<'a>(&self, fields: &'a JsonMap) -> &'a str {
        fields.get(&self.field).and_then(Json::as_str).unwrap_or_default()
    }

    fn insert(&self, text: &str, fields: &mut JsonMap) {
        let text = text.replace("\r\n", " ").replace(['\r', '\n'], " ");
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        let text = format!("{}{text}", self.text(fields));
        fields.insert(self.field.clone(), text.into());
    }

    /// None for a key that an input leaves to the pane.
    fn press(&self, press: &KeyPress, fields: &mut JsonMap) -> Option<Outcome> {
        match press.chord.as_str() {
            "enter" => {
                Some(Outcome::Submit { id: self.id.clone(), text: self.text(fields).to_string() })
            }
            "esc" => Some(Outcome::Cancel { id: self.id.clone() }),
            "backspace" => {
                let mut text = self.text(fields).to_string();
                if text.pop().is_none() {
                    return Some(Outcome::Ignored);
                }
                fields.insert(self.field.clone(), text.into());
                Some(Outcome::Done)
            }
            _ => {
                self.insert(press.text.as_deref()?, fields);
                Some(Outcome::Done)
            }
        }
    }

    fn row(&self, fields: &JsonMap) -> Row {
        let mut spans = self.prompt.clone();
        spans.push(Span::plain(self.text(fields)));
        Row { spans, ..Row::default() }
    }
}

#[cfg(test)]
mod tests;
