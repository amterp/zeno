//! What a program writes, one message to a line.

#![expect(clippy::needless_pass_by_value, reason = "what reads a part is given the part")]

use std::sync::Arc;

use serde_json::Value as Json;
use zeno_core::file_ref::{FileKind, FileRef, normalized};
use zeno_lua::pane_code::CallEnd;
use zeno_rows::{
    Align, At as ItemAt, Color, Column, Cut, Input, JsonMap, Key, List, ListSource, Made, Page,
    Row, Span, State, Style,
};

use crate::read::{At, Parts, Unknown, any, cells, count, flag, many, map, seq, text, whole, word};
use crate::request::{self, Asker, Request};

/// Each is measured for every row on screen.
const MOST_COLUMNS: usize = 64;

#[derive(Debug)]
pub(crate) enum FromProgram {
    Update(Box<Update>),
    Page(PageOf),
    Request(Request),
    /// Ends the request with this id.
    Cancel {
        id: u64,
    },
    Close,
}

/// What the pane should now hold.
#[derive(Debug)]
pub(crate) struct Update {
    /// The number of the last message that the program has handled.
    pub(crate) handled: u64,
    pub(crate) fields: JsonMap,
    pub(crate) focus: Option<String>,
    pub(crate) pieces: Option<Vec<Drawn>>,
    pub(crate) items: Vec<ItemsChange>,
    pub(crate) act: Vec<String>,
    pub(crate) title: Option<String>,
    pub(crate) notice: Option<String>,
    pub(crate) events: Vec<(String, JsonMap)>,
    /// Each with the number of the message that asked for it.
    pub(crate) answers: Vec<(u64, CallEnd)>,
}

/// A piece as a program gives it.
#[derive(Debug)]
pub(crate) enum Drawn {
    Line(Row),
    Input(Input),
    List(Box<DrawnList>),
}

#[derive(Debug)]
pub(crate) struct DrawnList {
    /// The name of what the list shows.
    pub(crate) source: String,
    /// The items stay in the program.
    pub(crate) asks: bool,
    pub(crate) max_items: Option<usize>,
    id: String,
    selected: Option<String>,
    filter: Option<String>,
    top: Option<String>,
    follow: Option<String>,
    height: Option<u16>,
    wrap: bool,
    columns: Vec<Column>,
    empty: Option<String>,
}

impl DrawnList {
    pub(crate) fn over(self, source: Arc<dyn ListSource>) -> List {
        List {
            id: self.id,
            source,
            selected: self.selected,
            filter: self.filter,
            top: self.top,
            follow: self.follow,
            height: self.height,
            wrap: self.wrap,
            columns: self.columns.into(),
            empty: self.empty,
        }
    }
}

/// A change to the items that Zeno keeps for a list.
#[derive(Debug)]
pub(crate) struct ItemsChange {
    pub(crate) source: String,
    pub(crate) items: Vec<Made>,
    /// The items replace all there were, and do not come after them.
    pub(crate) sets: bool,
}

/// The answer to an `ask`.
#[derive(Debug)]
pub(crate) struct PageOf {
    /// The number of the message that asked.
    pub(crate) ask: u64,
    /// Err when the page is not a right one, with what is wrong.
    pub(crate) answer: Result<Answer, String>,
}

#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) state: State,
    pub(crate) page: Page,
    pub(crate) generation: Option<u64>,
}

/// Reads a line. None for a message that Zeno does not know, which `unknown` has then.
pub(crate) fn read(
    line: &[u8],
    unknown: &Unknown,
    asker: &Asker,
) -> Result<Option<FromProgram>, String> {
    let value = serde_json::from_slice(line)
        .map_err(|wrong| format!("a line from the program is not JSON: {wrong}"))?;
    let at = At::Message(unknown);
    let mut parts = Parts::of(&at, value)?;
    let kind = parts.must("type", text)?;
    let message = match kind.as_str() {
        "update" => update(parts).map(|update| FromProgram::Update(Box::new(update)))?,
        "page" => {
            let ask = parts.must("ask", seq)?;
            FromProgram::Page(PageOf { ask, answer: page(parts) })
        }
        "close" => {
            parts.end();
            FromProgram::Close
        }
        "cancel" => {
            let id = parts.must("id", whole)?;
            parts.end();
            FromProgram::Cancel { id }
        }
        _ => {
            let Some(request) = request::read(&kind, parts, asker) else {
                unknown.note(format!("the message `{kind}`"));
                return Ok(None);
            };
            FromProgram::Request(request?)
        }
    };
    Ok(Some(message))
}

fn update(mut parts: Parts<'_>) -> Result<Update, String> {
    let update = Update {
        handled: parts.must("handled", seq)?,
        fields: parts.may("fields", map)?.unwrap_or_default(),
        focus: parts.may("focus", piece_id)?,
        pieces: parts.may("pieces", many(piece))?,
        items: parts.may("items", many(items_change))?.unwrap_or_default(),
        act: parts.may("act", many(text))?.unwrap_or_default(),
        title: parts.may("title", text)?,
        notice: parts.may("notice", text)?,
        events: parts.may("events", many(event))?.unwrap_or_default(),
        answers: parts.may("answers", many(call_answer))?.unwrap_or_default(),
    };
    parts.end();
    Ok(update)
}

fn page(mut parts: Parts<'_>) -> Result<Answer, String> {
    #[derive(Clone, Copy)]
    enum Is {
        Ready,
        Loading,
        NotConnected,
        Failed,
    }
    let is = word(&[
        ("ready", Is::Ready),
        ("loading", Is::Loading),
        ("not_connected", Is::NotConnected),
        ("failed", Is::Failed),
    ]);
    let is = parts.may("state", is)?.unwrap_or(Is::Ready);
    let error = parts.may("error", text)?;
    let machine = parts.may("machine", text)?;
    let answer = Answer {
        state: match is {
            Is::Ready => State::Ready,
            Is::Loading => State::Loading,
            Is::NotConnected => State::NotConnected(machine.unwrap_or_default()),
            Is::Failed => State::Failed(error.unwrap_or_else(|| "it failed".to_string())),
        },
        page: Page {
            total: parts.must("total", count)?,
            matching: parts.must("matching", count)?,
            from: parts.must("from", count)?,
            items: parts
                .must("items", many(item))?
                .into_iter()
                .map(|made| zeno_rows::Item::Made(Arc::new(made)))
                .collect(),
            at: parts.may("at", item_at)?,
        },
        generation: parts.may("generation", whole)?,
    };
    parts.end();
    Ok(answer)
}

fn item_at(at: &At<'_>, value: Json) -> Result<ItemAt, String> {
    let mut parts = Parts::of(at, value)?;
    let place = ItemAt { index: parts.must("index", count)?, exact: parts.must("exact", flag)? };
    parts.end();
    Ok(place)
}

fn piece_id(at: &At<'_>, value: Json) -> Result<String, String> {
    let id = text(at, value)?;
    if id.is_empty() || id.contains('.') {
        return Err(format!("`{at}` is a name without a dot, and is {id:?}"));
    }
    Ok(id)
}

fn piece(at: &At<'_>, value: Json) -> Result<Drawn, String> {
    let mut parts = Parts::of(at, value)?;
    let kind = parts.must("type", text)?;
    let piece = match kind.as_str() {
        "line" => Drawn::Line(parts.must("row", row)?),
        "input" => Drawn::Input(Input {
            id: parts.must("id", piece_id)?,
            field: parts.must("field", text)?,
            prompt: parts.may("prompt", many(span))?.unwrap_or_default(),
        }),
        "list" => Drawn::List(Box::new(list(&mut parts)?)),
        _ => return Err(format!("`{at}.type` is one of `line`, `input`, `list`")),
    };
    parts.end();
    Ok(piece)
}

fn list(parts: &mut Parts<'_>) -> Result<DrawnList, String> {
    Ok(DrawnList {
        id: parts.must("id", piece_id)?,
        source: parts.must("source", text)?,
        asks: parts.may("asks", flag)?.unwrap_or_default(),
        max_items: parts.may("max_items", |at, value| {
            let most = value.as_u64().filter(|most| *most > 0);
            let most = most.map_or_else(|| at.wants("a whole number from 1", &value), Ok)?;
            Ok(usize::try_from(most).unwrap_or(usize::MAX))
        })?,
        selected: parts.may("selected", text)?,
        filter: parts.may("filter", text)?,
        top: parts.may("top", text)?,
        follow: parts.may("follow", text)?,
        height: parts.may("height", cells)?,
        wrap: parts.may("wrap", flag)?.unwrap_or_default(),
        columns: parts.may("columns", columns)?.unwrap_or_default(),
        empty: parts.may("empty", text)?,
    })
}

fn columns(at: &At<'_>, value: Json) -> Result<Vec<Column>, String> {
    let columns = many(column)(at, value)?;
    if columns.len() > MOST_COLUMNS {
        return Err(format!("`{at}` has {}, and the most is {MOST_COLUMNS}", columns.len()));
    }
    Ok(columns)
}

fn column(at: &At<'_>, value: Json) -> Result<Column, String> {
    let mut parts = Parts::of(at, value)?;
    let align = word(&[("left", Align::Left), ("right", Align::Right)]);
    let column = Column {
        width: parts.may("width", cells)?,
        min: parts.may("min", cells)?.unwrap_or_default(),
        drop: parts.may("drop", cells)?,
        align: parts.may("align", align)?.unwrap_or_default(),
        cut: parts.may("cut", cut)?.unwrap_or_default(),
    };
    parts.end();
    Ok(column)
}

fn cut(at: &At<'_>, value: Json) -> Result<Cut, String> {
    word(&[("end", Cut::End), ("start", Cut::Start)])(at, value)
}

fn row(at: &At<'_>, value: Json) -> Result<Row, String> {
    let mut parts = Parts::of(at, value)?;
    let row = Row {
        spans: parts.must("spans", many(span))?,
        left: parts.may("left", many(span))?.unwrap_or_default(),
        right: parts.may("right", many(span))?.unwrap_or_default(),
        cut: parts.may("cut", cut)?.unwrap_or_default(),
        file: parts.may("file", file)?,
        link: parts.may("link", text)?,
    };
    parts.end();
    Ok(row)
}

fn span(at: &At<'_>, value: Json) -> Result<Span, String> {
    let mut parts = Parts::of(at, value)?;
    let span = Span {
        text: parts.must("text", text)?,
        style: Style {
            fg: parts.may("fg", color)?,
            bg: parts.may("bg", color)?,
            bold: parts.may("bold", flag)?.unwrap_or_default(),
            dim: parts.may("dim", flag)?.unwrap_or_default(),
        },
        file: parts.may("file", file)?,
        link: parts.may("link", text)?,
    };
    parts.end();
    Ok(span)
}

fn color(at: &At<'_>, value: Json) -> Result<Color, String> {
    value.as_str().and_then(Color::parse).ok_or_else(|| {
        format!(
            "`{at}` is one of the theme's colors, such as `blue` or `bright_red`, or a hex value \
             such as `#a42e80`"
        )
    })
}

pub(crate) fn file(at: &At<'_>, value: Json) -> Result<FileRef, String> {
    let mut parts = Parts::of(at, value)?;
    let kind = word(&[
        ("file", FileKind::File),
        ("directory", FileKind::Directory),
        ("symlink", FileKind::Symlink),
        ("other", FileKind::Other),
    ]);
    let file = FileRef {
        daemon: parts.must("daemon", text)?,
        machine: parts.may("machine", text)?.unwrap_or_default(),
        path: parts.must("path", |at, value| {
            let path = text(at, value)?;
            if !path.starts_with('/') {
                return Err(format!("`{at}` is an absolute path"));
            }
            Ok(normalized(&path))
        })?,
        kind: parts.may("kind", kind)?,
        size_bytes: parts.may("size_bytes", whole)?,
    };
    parts.end();
    Ok(file)
}

pub(crate) fn key(at: &At<'_>, value: Json) -> Result<Key, String> {
    match value {
        Json::Object(_) => file(at, value).map(Key::File),
        other => Key::from_json(&other)
            .map_or_else(|| at.wants("a string, a whole number or a file", &other), Ok),
    }
}

fn item(at: &At<'_>, value: Json) -> Result<Made, String> {
    let mut parts = Parts::of(at, value)?;
    let item = Made {
        key: parts.must("key", key)?,
        row: parts.must("row", row)?,
        text: parts.may("text", text)?,
        value: parts.may("value", map)?.map(Arc::new),
    };
    parts.end();
    Ok(item)
}

fn items_change(at: &At<'_>, value: Json) -> Result<ItemsChange, String> {
    let mut parts = Parts::of(at, value)?;
    parts.one_of(&["set", "append"])?;
    let source = parts.must("source", text)?;
    let set = parts.may("set", many(item))?;
    let sets = set.is_some();
    let items = match set {
        Some(items) => items,
        None => parts.must("append", many(item))?,
    };
    parts.end();
    Ok(ItemsChange { source, items, sets })
}

fn event(at: &At<'_>, value: Json) -> Result<(String, JsonMap), String> {
    let mut parts = Parts::of(at, value)?;
    let event = (parts.must("name", text)?, parts.may("value", map)?.unwrap_or_default());
    parts.end();
    Ok(event)
}

fn call_answer(at: &At<'_>, value: Json) -> Result<(u64, CallEnd), String> {
    let mut parts = Parts::of(at, value)?;
    let call = parts.must("call", seq)?;
    parts.one_of(&["result", "refused", "unknown"])?;
    let end = if let Some(result) = parts.may("result", any)? {
        CallEnd::Done(result)
    } else if let Some(why) = parts.may("refused", text)? {
        CallEnd::Refused(why)
    } else {
        CallEnd::Unknown(parts.must("unknown", text)?)
    };
    parts.end();
    Ok((call, end))
}

#[cfg(test)]
mod tests;
