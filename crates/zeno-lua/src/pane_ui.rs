//! `require("zeno.ui")`: the pieces that the `draw` of a pane type stacks, and the rows of its
//! lists (`docs/pane-types.md`, section 5).
//!
//! Each function checks all that it is given, so that a mistake is an error at the author's line.

use std::collections::BTreeMap;
use std::sync::Arc;

use mlua::{AnyUserData, Function, Lua, Table, UserData, Value};
use zeno_core::config::closest;
use zeno_core::file_ref::FileRef;
use zeno_rows::{Align, Color, Column, Cut, Input, Item, List, Piece, Row, Span, Style};

use crate::command::{Param, ParamType};
use crate::convert::json_to_lua;
use crate::given::GivenTable;
use crate::pane_run::PaneShared;
use crate::pane_source::source_of;
use crate::plugin::{Shared, located};
use crate::plugin_io::file_table;

/// What `require` takes for this module.
pub(crate) const MODULE: &str = "zeno.ui";

/// A piece, with the functions of the type's that go with it.
#[derive(Clone, Debug)]
pub(crate) struct Made {
    pub(crate) piece: Piece,
    /// Gives the row of an item, for a list.
    pub(crate) row: Option<Function>,
    /// For an input.
    pub(crate) submit: Option<Function>,
    pub(crate) cancel: Option<Function>,
}

impl UserData for Made {}

pub(crate) fn module(lua: &Lua, shared: &Arc<Shared>) -> mlua::Result<Table> {
    let ui = lua.create_table()?;
    let add = |name: &str, make: fn(Given, Option<&PaneShared>) -> Result<Made, String>| {
        let (what, shared) = (format!("ui.{name}"), Arc::clone(shared));
        let function = located(lua, move |lua, given: Value| {
            let given = Given::read(&what, &given);
            let pane = shared.pane().map(Arc::as_ref);
            let made = given.and_then(|given| make(given, pane)).and_then(|made| {
                let took = pane.map_or(Ok(()), |pane| pane.make_piece(made.size_bytes()));
                took.map_err(|why| format!("{what}: {why}"))?;
                Ok(made)
            });
            lua.create_userdata(made.map_err(mlua::Error::runtime)?)
        })?;
        ui.set(name, function)
    };
    add("line", |given, _| line(given))?;
    add("input", input)?;
    add("list", list)?;
    let written_out = located(lua, |_, given: Value| match given {
        Value::String(text) => Ok(printable(&text.to_string_lossy())),
        other => {
            let given = other.type_name();
            Err(mlua::Error::runtime(format!("ui.printable takes a string, not {given}")))
        }
    })?;
    ui.set("printable", written_out)?;
    Ok(ui)
}

/// The text with each control character written out, since a terminal would act on one and a row
/// leaves it out.
pub fn printable(text: &str) -> String {
    text.chars().fold(String::with_capacity(text.len()), |mut shown, character| {
        if character.is_control() {
            shown.extend(character.escape_debug());
        } else {
            shown.push(character);
        }
        shown
    })
}

fn line(given: Given) -> Result<Made, String> {
    let row = given.into_row()?;
    Ok(Made { piece: Piece::Line(row), row: None, submit: None, cancel: None })
}

fn input(mut given: Given, pane: Option<&PaneShared>) -> Result<Made, String> {
    given.takes(&["id", "field", "prompt", "submit", "cancel"])?;
    let id = given.id()?;
    let field = given.field("field", pane, Holds::Text)?;
    let field = field.ok_or_else(|| given.lacks("field", "the name of a `string` field"))?;
    let prompt = match given.named.remove("prompt") {
        None => Vec::new(),
        Some(Value::String(text)) => vec![Span::plain(text.to_string_lossy())],
        Some(Value::Table(spans)) => {
            spans_of(&spans, "`prompt`", &mut 0).map_err(|why| given.at(&why))?
        }
        Some(other) => return Err(given.wrong("prompt", "a string or a list of parts", &other)),
    };
    Ok(Made {
        piece: Piece::Input(Input { id, field, prompt }),
        row: None,
        submit: given.function("submit")?,
        cancel: given.function("cancel")?,
    })
}

fn list(mut given: Given, pane: Option<&PaneShared>) -> Result<Made, String> {
    given.takes(&[
        "id", "source", "row", "selected", "filter", "top", "follow", "height", "wrap", "columns",
        "empty",
    ])?;
    let id = given.id()?;
    let source = given.named.remove("source").unwrap_or(Value::Nil);
    let source = source_of(&source).map_err(|why| given.at(&why))?;
    let row = given.function("row")?;
    let row =
        row.ok_or_else(|| given.lacks("row", "a function of an item that returns its row"))?;
    let height = given.number("height", 1)?;
    let wrap = given.flag("wrap")?.unwrap_or(false);
    let columns = given.columns()?;
    if wrap && !columns.is_empty() {
        return Err(given.at("rows with `columns` do not wrap, so leave out one of the two"));
    }
    let list = List {
        selected: given.field("selected", pane, Holds::Key)?,
        filter: given.field("filter", pane, Holds::Text)?,
        top: given.field("top", pane, Holds::Key)?,
        follow: given.field("follow", pane, Holds::Flag)?,
        height,
        wrap,
        columns: columns.into(),
        empty: given.string("empty")?,
        ..List::new(id, source)
    };
    Ok(Made { piece: Piece::List(list), row: Some(row), submit: None, cancel: None })
}

/// What a field has to be able to hold for a piece to be bound to it.
#[derive(Clone, Copy)]
enum Holds {
    Text,
    Flag,
    /// The key of an item. There is none while the list is empty.
    Key,
}

impl Holds {
    fn check(self, field: &Param) -> Result<(), String> {
        let (fits, wanted) = match self {
            Holds::Text => (field.kind == ParamType::String, "`string`"),
            Holds::Flag => (field.kind == ParamType::Bool, "`bool`"),
            Holds::Key => {
                let kinds = [ParamType::String, ParamType::Int, ParamType::File, ParamType::Pane];
                (kinds.contains(&field.kind), "`string`, `int` or `file`, as the item's key is")
            }
        };
        if field.repeatable || !fits {
            return Err(format!("the field `{}` has to be a {wanted}", field.name));
        }
        if matches!(self, Holds::Key) && field.required && field.default.is_none() {
            return Err(format!(
                "the field `{}` has no value while the list is empty: make it `optional`, or give \
                 it a `default`",
                field.name
            ));
        }
        Ok(())
    }
}

/// The table that one of the functions was given.
struct Given {
    what: String,
    named: BTreeMap<String, Value>,
    /// By its place, from 1.
    listed: BTreeMap<i64, Value>,
}

impl Given {
    fn read(what: &str, given: &Value) -> Result<Given, String> {
        let Value::Table(table) = given else {
            return Err(format!("{what} takes a table, and was given {}", named(given)));
        };
        let (named, listed) = parts(table).map_err(|why| format!("{what}: {why}"))?;
        Ok(Given { what: what.to_string(), named, listed })
    }

    fn at(&self, why: &str) -> String {
        format!("{}: {why}", self.what)
    }

    fn lacks(&self, name: &str, wanted: &str) -> String {
        self.at(&format!("it needs `{name}`, {wanted}"))
    }

    fn wrong(&self, name: &str, wanted: &str, given: &Value) -> String {
        self.at(&format!("`{name}` is {wanted}, and was given {}", named(given)))
    }

    fn takes(&self, known: &[&str]) -> Result<(), String> {
        if !self.listed.is_empty() {
            return Err(self.at("it takes options by name, and was given a list"));
        }
        refuse_unknown(&self.named, known, "it").map_err(|why| self.at(&why))
    }

    fn id(&mut self) -> Result<String, String> {
        let wanted = "a name that no other piece has";
        let Some(id) = self.string("id")? else { return Err(self.lacks("id", wanted)) };
        if id.is_empty() || id.contains('.') {
            return Err(self.at("`id` is not empty and has no `.` in it"));
        }
        self.what = format!("{} `{id}`", self.what);
        Ok(id)
    }

    fn string(&mut self, name: &str) -> Result<Option<String>, String> {
        match self.named.remove(name) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.to_string_lossy())),
            Some(other) => Err(self.wrong(name, "a string", &other)),
        }
    }

    fn flag(&mut self, name: &str) -> Result<Option<bool>, String> {
        match self.named.remove(name) {
            None => Ok(None),
            Some(Value::Boolean(flag)) => Ok(Some(flag)),
            Some(other) => Err(self.wrong(name, "true or false", &other)),
        }
    }

    fn number(&mut self, name: &str, least: u16) -> Result<Option<u16>, String> {
        let Some(given) = self.named.remove(name) else { return Ok(None) };
        let number = given.as_integer().and_then(|number| u16::try_from(number).ok());
        number.filter(|number| *number >= least).map(Some).ok_or_else(|| {
            let given = match &given {
                Value::Integer(number) => number.to_string(),
                other => named(other),
            };
            self.at(&format!("`{name}` is a whole number, {least} or more, and was given {given}"))
        })
    }

    fn function(&mut self, name: &str) -> Result<Option<Function>, String> {
        match self.named.remove(name) {
            None => Ok(None),
            Some(Value::Function(function)) => Ok(Some(function)),
            Some(other) => Err(self.wrong(name, "a function", &other)),
        }
    }

    /// The name of a field of the type's. Only a pane's own code knows which there are.
    fn field(
        &mut self,
        name: &str,
        pane: Option<&PaneShared>,
        holds: Holds,
    ) -> Result<Option<String>, String> {
        let Some(field) = self.string(name)? else { return Ok(None) };
        if let Some(pane) = pane {
            let checked = pane.declaration.field(&field).and_then(|field| holds.check(field));
            checked.map_err(|why| self.at(&format!("`{name}`: {why}")))?;
        }
        Ok(Some(field))
    }

    fn columns(&mut self) -> Result<Vec<Column>, String> {
        let columns = match self.named.remove("columns") {
            None => return Ok(Vec::new()),
            Some(Value::Table(columns)) => columns,
            Some(other) => return Err(self.wrong("columns", "a list of tables", &other)),
        };
        let columns = Given::read(&self.at("`columns`"), &Value::Table(columns))?;
        columns.no_names()?;
        let column = |(at, given): (&i64, &Value)| {
            let mut given = Given::read(&self.at(&format!("`columns[{at}]`")), given)?;
            given.takes(&["width", "min", "drop", "align", "cut"])?;
            let (width, min) = (given.number("width", 1)?, given.number("min", 1)?);
            if width.is_some() && min.is_some() {
                return Err(given.at("it has a `width`, or shares what is left and has a `min`"));
            }
            Ok(Column {
                width,
                min: min.unwrap_or(0),
                drop: given.number("drop", 1)?,
                align: given.word("align", &[("left", Align::Left), ("right", Align::Right)])?,
                cut: given.word("cut", &[("end", Cut::End), ("start", Cut::Start)])?,
            })
        };
        columns.listed.iter().map(column).collect()
    }

    fn word<T: Copy + Default>(&mut self, name: &str, words: &[(&str, T)]) -> Result<T, String> {
        let Some(given) = self.string(name)? else { return Ok(T::default()) };
        let found = words.iter().find(|(word, _)| *word == given).map(|(_, means)| *means);
        found.ok_or_else(|| {
            let known = words.iter().map(|(word, _)| format!("\"{word}\"")).collect::<Vec<_>>();
            self.at(&format!("`{name}` is {}, and was given {given:?}", known.join(" or ")))
        })
    }

    fn no_names(&self) -> Result<(), String> {
        match self.named.keys().next() {
            Some(name) => Err(self.at(&format!("it is a list, and has `{name}`"))),
            None => Ok(()),
        }
    }

    fn into_row(self) -> Result<Row, String> {
        row_of(self.named, &self.listed).map_err(|why| format!("{}: {why}", self.what))
    }
}

/// What a list's `row` returned for one item.
pub(crate) fn row(given: &Value) -> Result<Row, String> {
    let Value::Table(table) = given else {
        return Err(format!(
            "a row is a list of parts, `{{ {{ \"text\" }} }}`, and this one is {}",
            named(given)
        ));
    };
    let (named, listed) = parts(table)?;
    row_of(named, &listed)
}

/// The item as the type's functions see it.
pub(crate) fn item_value(lua: &Lua, item: &Item) -> mlua::Result<Value> {
    json_to_lua(lua, &item.to_json())
}

/// The most that `draw` may return, and the most that the rows on screen may take. One table may be
/// given many times, which takes little of Lua's memory and is copied each time.
pub(crate) const MOST_DRAWN_BYTES: usize = 16 * 1024 * 1024;

impl Made {
    fn size_bytes(&self) -> usize {
        size_of::<Made>()
            + match &self.piece {
                Piece::Line(row) => row.size_bytes(),
                Piece::Input(Input { id, field, prompt }) => {
                    id.len() + field.len() + prompt.iter().map(Span::size_bytes).sum::<usize>()
                }
                Piece::List(List { id, empty, columns, .. }) => {
                    let empty = empty.as_ref().map_or(0, String::len);
                    id.len() + empty + columns.len() * size_of::<Column>()
                }
            }
    }
}

/// The pieces that `draw` returned.
pub(crate) fn drawn(given: Option<&Value>) -> Result<Vec<Made>, String> {
    let wanted = "`draw` returns a list of what `ui.line`, `ui.input` and `ui.list` give";
    let table = match given {
        Some(Value::Table(table)) => table,
        other => {
            return Err(format!("{wanted}, and returned {}", named(other.unwrap_or(&Value::Nil))));
        }
    };
    let (names, listed) = parts(table).map_err(|why| format!("{wanted}: {why}"))?;
    if let Some(name) = names.keys().next() {
        return Err(format!("{wanted}, and this one has `{name}`"));
    }
    let mut drawn_bytes = 0;
    let skipped = |value: &&Value| matches!(value, Value::Nil | Value::Boolean(false));
    let made = listed.iter().filter(|(_, value)| !skipped(value)).map(|(at, value)| {
        let made = value.as_userdata().map(AnyUserData::borrow::<Made>);
        let Some(Ok(made)) = made else {
            return Err(format!("{wanted}, and has {} at {at}", named(value)));
        };
        drawn_bytes += made.size_bytes();
        if drawn_bytes > MOST_DRAWN_BYTES {
            return Err("`draw` returned more than 16 MiB: give only what a screen has room for, \
                        and put the rest in a list"
                .to_string());
        }
        Ok(made.clone())
    });
    made.collect()
}

fn row_of(
    mut named: BTreeMap<String, Value>,
    listed: &BTreeMap<i64, Value>,
) -> Result<Row, String> {
    if let Some(name) = named.keys().find(|name| STYLES.contains(&name.as_str())) {
        return Err(format!(
            "`{name}` is of one part of a row: write {{ {{ \"text\", {name} = ... }} }}, with the \
             part in a table of its own"
        ));
    }
    refuse_unknown(&named, &["left", "right", "cut", "file", "link"], "a row")?;
    leave_out_false(&mut named);
    let mut taken_bytes = 0;
    let mut edge = |name: &str| match named.remove(name) {
        None => Ok(Vec::new()),
        Some(Value::Table(parts)) => spans_of(&parts, &format!("`{name}`"), &mut taken_bytes),
        Some(Value::String(text)) => Err(bare(&text.to_string_lossy(), &format!("`{name}`"))),
        Some(other) => Err(format!("`{name}` is a list of parts, and not {}", self::named(&other))),
    };
    let (left, right) = (edge("left")?, edge("right")?);
    let cut = match named.remove("cut") {
        None => Cut::End,
        Some(Value::String(word)) if word == "end" => Cut::End,
        Some(Value::String(word)) if word == "start" => Cut::Start,
        Some(other) => {
            let given = match &other {
                Value::String(word) => format!("{:?}", word.to_string_lossy()),
                other => self::named(other),
            };
            return Err(format!("`cut` is \"end\" or \"start\", and was given {given}"));
        }
    };
    Ok(Row {
        spans: listed_spans(listed, "a row", &mut taken_bytes)?,
        left,
        right,
        cut,
        file: file_of(named.remove("file"))?,
        link: link_of(named.remove("link"))?,
    })
}

/// What a part of a row has beside its text and what it stands for.
const STYLES: [&str; 4] = ["fg", "bg", "bold", "dim"];

fn spans_of(table: &Table, what: &str, taken_bytes: &mut usize) -> Result<Vec<Span>, String> {
    let (named, listed) = parts(table)?;
    if let Some(name) = named.keys().next() {
        return Err(format!(
            "{what} is a list of parts, and has `{name}`: write {{ {{ \"text\", {name} = ... }} }}"
        ));
    }
    listed_spans(&listed, what, taken_bytes)
}

/// One for each place up to the last, so that a part left out keeps its column. `taken_bytes` is what
/// the row has so far.
fn listed_spans(
    listed: &BTreeMap<i64, Value>,
    what: &str,
    taken_bytes: &mut usize,
) -> Result<Vec<Span>, String> {
    let last = listed.keys().next_back().copied().unwrap_or(0);
    if last > MOST_PARTS {
        return Err(format!("{what} has {last} parts, and the most is {MOST_PARTS}"));
    }
    (1..=last)
        .map(|at| match listed.get(&at) {
            None | Some(Value::Nil | Value::Boolean(false)) => Ok(Span::default()),
            Some(Value::Table(part)) => {
                let span = span(part).map_err(|why| format!("part {at} of {what}: {why}"))?;
                *taken_bytes += span.size_bytes();
                if *taken_bytes > MOST_DRAWN_BYTES {
                    return Err("a row takes more than 16 MiB".to_string());
                }
                Ok(span)
            }
            Some(Value::String(text)) => Err(bare(&text.to_string_lossy(), what)),
            Some(other) => Err(format!(
                "{what} is a list of parts, each a table with its text first, and has {} at {at}",
                named(other)
            )),
        })
        .collect()
}

/// More than fit on any screen.
const MOST_PARTS: i64 = 1000;

/// The mistake that is made most: the text of a part without a table around it.
fn bare(text: &str, what: &str) -> String {
    const SHOWN: usize = 40;
    let shown = match text.char_indices().nth(SHOWN) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    };
    format!(
        "each part of {what} is a table with its text first: write {{ {shown:?} }} and not only \
         {shown:?}"
    )
}

fn span(part: &Table) -> Result<Span, String> {
    let (mut named, mut listed) = parts(part)?;
    let text = match listed.remove(&1) {
        Some(Value::String(text)) => text.to_string_lossy(),
        Some(number @ (Value::Integer(_) | Value::Number(_))) => {
            number.to_string().map_err(|error| error.to_string())?
        }
        Some(Value::Table(_)) => {
            return Err("it is a list of parts itself: a row has one level of them".to_string());
        }
        other => {
            let given = self::named(&other.unwrap_or(Value::Nil));
            return Err(format!("its text comes first, and that is {given}"));
        }
    };
    if !listed.is_empty() {
        return Err("it has one text: put each other one in a table of its own".to_string());
    }
    refuse_unknown(&named, &["fg", "bg", "bold", "dim", "link", "file"], "it")?;
    leave_out_false(&mut named);
    let mut color = |name: &str| match named.remove(name) {
        None => Ok(None),
        Some(Value::String(given)) => {
            let given = given.to_string_lossy();
            Color::parse(&given).map(Some).ok_or_else(|| {
                format!(
                    "`{name}` is {given:?}, and a color is one of the theme's, such as \"red\" or \
                     \"bright_red\", or a hex value such as \"#a42e80\""
                )
            })
        }
        Some(other) => {
            Err(format!("`{name}` is the name of a color, and not {}", self::named(&other)))
        }
    };
    let (fg, bg) = (color("fg")?, color("bg")?);
    let mut flag = |name: &str| match named.remove(name) {
        None => Ok(false),
        Some(Value::Boolean(flag)) => Ok(flag),
        Some(other) => Err(format!("`{name}` is true or false, and not {}", self::named(&other))),
    };
    let style = Style { fg, bg, bold: flag("bold")?, dim: flag("dim")? };
    Ok(Span {
        text,
        style,
        file: file_of(named.remove("file"))?,
        link: link_of(named.remove("link"))?,
    })
}

/// So that `fg = item.directory and "blue"` says nothing of another item.
fn leave_out_false(named: &mut BTreeMap<String, Value>) {
    named.retain(|_, value| !matches!(value, Value::Boolean(false)));
}

fn file_of(given: Option<Value>) -> Result<Option<FileRef>, String> {
    match given {
        None => Ok(None),
        Some(Value::Table(file)) => {
            file_table("`file`", file).map(Some).map_err(|error| crate::runtime::describe(&error))
        }
        Some(other) => Err(format!(
            "`file` is a file, such as `zeno.fs.file` gives, and not {}",
            named(&other)
        )),
    }
}

fn link_of(given: Option<Value>) -> Result<Option<String>, String> {
    match given {
        None => Ok(None),
        Some(Value::String(link)) => Ok(Some(link.to_string_lossy())),
        Some(other) => Err(format!("`link` is a URL, and not {}", named(&other))),
    }
}

/// What a table holds by name, and what by place.
type Parts = (BTreeMap<String, Value>, BTreeMap<i64, Value>);

fn parts(table: &Table) -> Result<Parts, String> {
    let (mut named, mut listed) = (BTreeMap::new(), BTreeMap::new());
    for pair in GivenTable::of(table).pairs::<Value, Value>() {
        match pair.map_err(|error| crate::runtime::describe(&error))? {
            (Value::String(name), value) => drop(named.insert(name.to_string_lossy(), value)),
            (Value::Integer(at), value) if at >= 1 => drop(listed.insert(at, value)),
            (key, _) => return Err(format!("it has {} as a key", self::named(&key))),
        }
    }
    Ok((named, listed))
}

/// Refuses an option that nobody knows, with the known one it is most like.
pub(crate) fn refuse_unknown(
    given: &BTreeMap<String, Value>,
    known: &[&str],
    what: &str,
) -> Result<(), String> {
    let Some(unknown) = given.keys().find(|key| !known.contains(&key.as_str())) else {
        return Ok(());
    };
    let meant =
        closest(unknown, known).map_or_else(String::new, |it| format!(" Did you mean `{it}`?"));
    Err(format!("{what} has `{unknown}`, and it takes only {}.{meant}", known.join(", ")))
}

pub(crate) fn named(value: &Value) -> String {
    match value {
        Value::Nil => "nothing".to_string(),
        Value::Integer(_) | Value::Number(_) => "a number".to_string(),
        other => format!("a {}", other.type_name()),
    }
}
