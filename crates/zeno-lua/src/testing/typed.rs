//! Panes of the types that the plugin under test defines, each with its code running
//! (`docs/lua-plugins.md`, section 5.4).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Deserialize;
use zeno_core::diagnostics::poison;
use zeno_core::file_ref::{FileRef, normalized};
use zeno_core::input::Chord;
use zeno_core::pane_type::Content;
use zeno_rows::{Frame, LaidRow, RowsInput, Size, one_cell_each, with_shift};

use super::FixturePane;
use super::harness::Harness;
use crate::command::read_params;
use crate::host::{Json, JsonMap};
use crate::pane_code::{Behavior, Call, CallEnd, CameAt, Ended, Place, Queued, Sink, Told, Update};
use crate::pane_run::{PaneCode, TypeCode};
use crate::pane_type::whole_name;
use crate::runtime::{FirstCommand, PluginType};

const NO_SIZE: &str = "a page has no size in cells";

/// The size of a pane that a test opens without one.
const SIZE: GivenSize = GivenSize { cols: 80, rows: 24 };

/// The daemon's side of one pane that a type's code runs in.
#[derive(Debug)]
pub(super) struct TypedPane {
    type_name: String,
    args: JsonMap,
    /// None for a page, which has no cells.
    size: Option<Size>,
    of: Arc<TypeCode>,
    code: PaneCode,
    shown: Arc<Shown>,
}

/// What the pane holds and has sent.
#[derive(Debug, Default)]
struct Shown(Mutex<Held>);

#[derive(Debug, Default)]
struct Held {
    fields: JsonMap,
    focus: Option<String>,
    title: Option<String>,
    notice: Option<String>,
    failed: Option<String>,
    events: Vec<Json>,
    /// What a pane of rows shows.
    frame: Option<Frame>,
    ended: BTreeMap<u64, CallEnd>,
    /// Every call made in the pane.
    called: BTreeSet<u64>,
    /// Set once the code that shows itself here has been replaced or its pane is closed.
    gone: bool,
}

impl Shown {
    fn held(&self) -> MutexGuard<'_, Held> {
        poison::lock(&self.0, "plugin.test.pane")
    }
}

impl Sink for Shown {
    fn update(&self, update: Update) -> bool {
        let mut held = self.held();
        if held.gone {
            return false;
        }
        if let Some(fields) = update.fields {
            held.fields = fields;
        }
        if let Some(focus) = update.focus {
            held.focus = Some(focus).filter(|focus| !focus.is_empty());
        }
        if let Some(title) = update.title {
            held.title = Some(title).filter(|title| !title.is_empty());
        }
        held.frame = update.frame.or(held.frame.take());
        held.notice = update.notice.or(held.notice.take());
        held.ended.extend(update.answers.into_iter().map(|answer| (answer.id, answer.end)));
        held.events.extend(
            update
                .events
                .into_iter()
                .map(|event| serde_json::json!({ "name": event.name, "value": event.value })),
        );
        true
    }

    fn failed(&self, why: String) -> bool {
        let mut held = self.held();
        held.failed = Some(why);
        !held.gone
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GivenSize {
    cols: u16,
    rows: u16,
}

impl From<GivenSize> for Size {
    fn from(given: GivenSize) -> Size {
        Size { cols: given.cols, rows: given.rows }
    }
}

/// A row and a column of a pane, from 1.
#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GivenCell {
    row: u16,
    #[serde(default = "first_column")]
    col: u16,
}

fn first_column() -> u16 {
    1
}

/// How a call of a method stands.
pub(super) enum Called {
    Waits(u64),
    Ended(CallEnd),
}

impl TypedPane {
    /// Starts `code` with what the pane has saved.
    fn start(
        pane: &str,
        of: Arc<TypeCode>,
        type_name: String,
        args: JsonMap,
        size: Option<Size>,
        held: Held,
    ) -> TypedPane {
        let (fields, focus) = (held.fields.clone(), held.focus.clone());
        let shown = Arc::new(Shown(Mutex::new(held)));
        let code = of.start(pane, Arc::clone(&shown) as Arc<dyn Sink>);
        code.tell(Told::Open { args: args.clone(), fields, focus, size, on_screen: true });
        TypedPane { type_name, args, size, of, code, shown }
    }

    fn end(&self) {
        self.shown.held().gone = true;
        self.code.tell(Told::Closing { restarts: false });
    }
}

impl Harness {
    fn type_named(&self, name: &str) -> Result<PluginType, String> {
        let types = self.runtime.pane_types().unwrap_or_default();
        let known: Vec<_> = types.iter().map(|each| format!("`{}`", each.name)).collect();
        types.into_iter().find(|each| each.name == name).ok_or_else(|| match known.as_slice() {
            [] => format!("there is no pane type `{name}`: the plugin defines none"),
            known => format!("there is no pane type `{name}`: the plugin has {}", known.join(", ")),
        })
    }

    /// Opens a pane of a type the plugin defines, as `zeno pane new --type` does.
    pub(super) fn open_type(
        &mut self,
        name: &str,
        mut given: JsonMap,
    ) -> Result<FixturePane, String> {
        let wrong = |why: String| format!("t.open_type: {why}");
        let name = &*whole_name(self.source.id(), name);
        let named = |what: &str, given: Option<Json>| match given {
            None => Ok(JsonMap::new()),
            Some(Json::Object(fields)) => Ok(fields),
            // An empty Lua table is an empty list.
            Some(Json::Array(items)) if items.is_empty() => Ok(JsonMap::new()),
            Some(_) => Err(wrong(format!("`{what}` is a table of names"))),
        };
        let found = self.type_named(name).map_err(wrong)?;
        let said = found.read.map_err(wrong)?;
        let args = named("args", given.remove("args"))?;
        let args = read_params(name, &said.declaration.args, &args, &*self.clock).map_err(wrong)?;
        let is_given_command = given.remove("command").is_some();
        if let Some(FirstCommand::From(code)) = found.first_command.filter(|_| !is_given_command) {
            code.first_command(&args).map_err(wrong)?;
        }
        let fields = named("fields", given.remove("fields"))?;
        let is_page = said.declaration.content == Content::Web;
        let size: Option<GivenSize> = match given.remove("size") {
            Some(_) if is_page => return Err(wrong(NO_SIZE.to_string())),
            Some(size) => serde_json::from_value(size)
                .map_err(|error| wrong(format!("`size` has `cols` and `rows`: {error}")))?,
            None => (!is_page).then_some(SIZE),
        };
        let size = size.map(Size::from);
        let Some(code) = found.code else {
            return Err(wrong(format!("`{name}` runs no code, so there is nothing to test")));
        };
        given.insert("type".to_string(), name.into());
        given.insert("content".to_string(), said.declaration.content.as_str().into());
        let pane = self.pane(&given)?;
        let held = Held { fields, ..Held::default() };
        let typed = TypedPane::start(&pane.id, code, name.to_string(), args, size, held);
        self.typed.insert(pane.id.clone(), typed);
        self.settle();
        Ok(pane)
    }

    fn typed_pane(&mut self, what: &str, reference: &str) -> Result<&mut TypedPane, String> {
        let id = self.pane_id(reference).map_err(|error| format!("{what}: {error}"))?;
        self.typed
            .get_mut(&id)
            .ok_or_else(|| format!("{what}: `{reference}` was not opened by t.open_type"))
    }

    /// The rows of a pane down to the last that is not blank.
    pub(super) fn rows_of_type(
        &mut self,
        what: &str,
        reference: &str,
    ) -> Result<Vec<LaidRow>, String> {
        let typed = self.typed_pane(what, reference)?;
        let held = typed.shown.held();
        let (Some(frame), Some(size)) = (&held.frame, typed.size) else {
            return Err(match &held.failed {
                Some(why) => format!("{what}: the pane shows no rows, since its type broke: {why}"),
                None => format!("{what}: the pane's type does not draw rows"),
            });
        };
        let mut rows = frame.laid_out(size, one_cell_each).rows;
        while rows.last().is_some_and(|row| !row.selected && row.text().trim_end().is_empty()) {
            rows.pop();
        }
        Ok(rows)
    }

    /// Gives a pane of rows an input, and says whether the code came to it or why not.
    fn rows_input(&mut self, what: &str, reference: &str, input: RowsInput) -> Result<(), String> {
        let became = Arc::new(Mutex::new(None));
        let over = {
            let became = Arc::clone(&became);
            move |ended| *poison::lock(&became, "plugin.test.input") = Some(ended)
        };
        let typed = self.typed_pane(what, reference)?;
        // The person has read it.
        typed.shown.held().notice = None;
        for queued in Queued::together(vec![input], over) {
            typed.code.tell(Told::Input(queued));
        }
        self.settle();
        let ended = *poison::lock(&became, "plugin.test.input");
        match ended {
            Some(Ended::NoText) => Err(format!("{what}: no input or filter has the keys")),
            Some(Ended::Undone) => Err(format!(
                "{what}: the pane could not keep or show what came of it, and undid it"
            )),
            Some(Ended::Dropped) => Err(format!(
                "{what}: it waited for a list that took too long, or the keys went elsewhere"
            )),
            Some(Ended::Unread) => Err(format!("{what}: the code of the pane's type has stopped")),
            Some(Ended::Done) | None => Ok(()),
        }
    }

    /// Types text into the input or the filter that has the keys.
    pub(super) fn type_text(&mut self, reference: &str, text: String) -> Result<(), String> {
        self.rows_of_type("t.type_text", reference)?;
        self.rows_input("t.type_text", reference, RowsInput::Paste(text))
    }

    pub(super) fn click(&mut self, reference: &str, at: GivenCell) -> Result<(), String> {
        const WHAT: &str = "t.click";
        self.rows_of_type(WHAT, reference)?;
        let typed = self.typed_pane(WHAT, reference)?;
        let cell = at.row.checked_sub(1).zip(at.col.checked_sub(1));
        let under = cell.and_then(|cell| {
            typed.shown.held().frame.as_ref()?.under(cell, typed.size?, one_cell_each)
        });
        let under = under.ok_or_else(|| {
            let GivenCell { row, col } = at;
            format!("{WHAT}: there is no list or input at row {row}, column {col}")
        })?;
        self.rows_input(WHAT, reference, RowsInput::Click(under))
    }

    /// Drops files on a pane, and in one of rows at a place in it.
    pub(super) fn drop_files(
        &mut self,
        reference: &str,
        mut files: Vec<FileRef>,
        at: Option<GivenCell>,
    ) -> Result<(), String> {
        const WHAT: &str = "t.drop";
        for file in &mut files {
            file.path = normalized(&file.path);
            if file.daemon.is_empty() {
                file.daemon.clone_from(&self.host.recorded().world.machine.daemon);
            }
        }
        let wrong = |why: String| format!("{WHAT}: {why}");
        let name = self.typed_pane(WHAT, reference)?.type_name.clone();
        let declared = self.type_named(&name).and_then(|found| found.read).map_err(wrong)?;
        if !declared.declaration.takes_drops {
            return Err(wrong(format!("`{name}` has no `drop`")));
        }
        if declared.declaration.content == Content::Rows {
            self.rows_of_type(WHAT, reference)?;
            let typed = self.typed_pane(WHAT, reference)?;
            let cell = at.and_then(|at| at.row.checked_sub(1).zip(at.col.checked_sub(1)));
            let dropped = typed.shown.held().frame.as_ref().and_then(|frame| {
                let under = cell.and_then(|cell| frame.under(cell, typed.size?, one_cell_each));
                frame.dropped(files, under)
            });
            let dropped =
                dropped.ok_or_else(|| wrong("the list has lost the item there".to_string()))?;
            return self.rows_input(WHAT, reference, RowsInput::Drop(dropped));
        }
        let typed = self.typed_pane(WHAT, reference)?;
        // The person has read it.
        typed.shown.held().notice = None;
        typed.code.tell(Told::Drop { files, place: Place::default() });
        self.settle();
        Ok(())
    }

    /// Presses a key: any in a pane of rows, and in any other one that its type declares.
    pub(super) fn type_key(&mut self, reference: &str, chord: &str) -> Result<(), String> {
        let wrong = |why: String| format!("t.key: {why}");
        let name = self.typed_pane("t.key", reference)?.type_name.clone();
        let declared = self.type_named(&name).and_then(|found| found.read).map_err(wrong)?;
        if declared.declaration.content == Content::Rows {
            let pressed = Chord::parse(&with_shift(chord)).map_err(wrong)?.pressed();
            return self.rows_input("t.key", reference, RowsInput::Key(pressed));
        }
        let pressed = Chord::parse(chord).map_err(wrong)?;
        let keys = declared.declaration.keys;
        let Some(chord) = keys.into_iter().find(|key| Chord::parse(key) == Ok(pressed)) else {
            return Err(wrong(format!("`{name}` has no key `{chord}`")));
        };
        let typed = self.typed_pane("t.key", reference)?;
        // The person has read it.
        typed.shown.held().notice = None;
        typed.code.tell(Told::Key { chord, came: CameAt::now(), place: Place::default() });
        self.settle();
        Ok(())
    }

    pub(super) fn resize(&mut self, reference: &str, size: GivenSize) -> Result<(), String> {
        let typed = self.typed_pane("t.resize", reference)?;
        let held = typed.size.as_mut().ok_or_else(|| format!("t.resize: {NO_SIZE}"))?;
        *held = size.into();
        let size = *held;
        typed.code.tell(Told::Resized(size));
        self.settle();
        Ok(())
    }

    /// Calls a method of the pane's type, from the pane `caller` or from no pane.
    pub(super) fn call_type(
        &mut self,
        reference: &str,
        method: &str,
        args: &JsonMap,
        caller: Option<String>,
    ) -> Result<Called, String> {
        let wrong = |why: String| format!("t.call: {why}");
        let name = self.typed_pane("t.call", reference)?.type_name.clone();
        let found = self.type_named(&name).and_then(|found| found.read).map_err(wrong)?;
        let methods = found.declaration.methods;
        let Some(declared) = methods.into_iter().find(|each| each.name == method) else {
            return Err(wrong(format!("`{name}` has no method `{method}`")));
        };
        let args = read_params(&format!("{name}.{method}"), &declared.args, args, &*self.clock)
            .map_err(wrong)?;
        self.last_call += 1;
        let id = self.last_call;
        let call = Call { method: method.to_string(), args, caller, through: Vec::new() };
        let typed = self.typed_pane("t.call", reference)?;
        typed.shown.held().called.insert(id);
        typed.code.tell(Told::Call { id, call });
        self.settle();
        self.call_of_type(reference, id)
    }

    /// How a call stands that waited when it was made.
    pub(super) fn call_of_type(&mut self, reference: &str, id: u64) -> Result<Called, String> {
        let held = self.typed_pane("t.call_ended", reference)?.shown.held();
        if !held.called.contains(&id) {
            return Err(format!("t.call_ended: there is no call {id} of this pane"));
        }
        Ok(held.ended.get(&id).cloned().map_or(Called::Waits(id), Called::Ended))
    }

    pub(super) fn cancel_call_of_type(&mut self, reference: &str, id: u64) -> Result<(), String> {
        self.typed_pane("t.cancel_call", reference)?.code.tell(Told::CancelCall { id });
        self.settle();
        Ok(())
    }

    /// What the pane holds, says and has sent.
    pub(super) fn view_of_type(&mut self, reference: &str) -> Result<Json, String> {
        let rows = self.rows_of_type("t.view", reference).ok();
        let rows = rows.map(|rows| {
            rows.iter().map(|row| row.text().trim_end().to_string()).collect::<Vec<_>>()
        });
        let pane = self.pane_id(reference)?;
        let document = self.host.recorded().written.get(&pane).map(|document| {
            crate::canvas_document::serialize(document, serde_json::value::Serializer)
        });
        let document = document.transpose().map_err(|error| format!("t.view: {error}"))?;
        let typed = self.typed_pane("t.view", reference)?;
        let held = typed.shown.held();
        Ok(serde_json::json!({
            "fields": held.fields,
            "focus": held.focus,
            "title": held.title,
            "notice": held.notice,
            "failed": held.failed,
            "events": held.events,
            "rows": rows,
            "document": document,
        }))
    }

    pub(super) fn close_type(&mut self, pane: &str) {
        if let Some(typed) = self.typed.remove(pane) {
            typed.end();
        }
    }

    /// Ends the code of every pane, as a daemon that stops or hands over does. What each holds
    /// stays for the code that starts next.
    pub(super) fn end_types(&mut self) {
        self.typed.values().for_each(TypedPane::end);
    }

    /// Starts the code again in each pane whose plugin has been loaded since, with what the pane
    /// has saved. A pane whose type is gone keeps what it holds.
    pub(super) fn start_types_again(&mut self) {
        let types = self.runtime.pane_types().unwrap_or_default();
        for (pane, typed) in &mut self.typed {
            let Some(found) = types.iter().find(|each| each.name == typed.type_name) else {
                continue;
            };
            let Some(code) = found.code.as_ref().filter(|code| !Arc::ptr_eq(code, &typed.of))
            else {
                continue;
            };
            typed.end();
            let held = {
                let mut held = typed.shown.held();
                let called = std::mem::take(&mut held.called);
                let mut ended = std::mem::take(&mut held.ended);
                for id in &called {
                    ended.entry(*id).or_insert_with(|| {
                        CallEnd::Unknown(
                            "The code of the pane's type was stopped before the method ended."
                                .to_string(),
                        )
                    });
                }
                Held {
                    fields: std::mem::take(&mut held.fields),
                    focus: held.focus.take(),
                    title: held.title.take(),
                    frame: held.frame.take(),
                    events: std::mem::take(&mut held.events),
                    ended,
                    called,
                    ..Held::default()
                }
            };
            let (name, args) = (typed.type_name.clone(), typed.args.clone());
            *typed = TypedPane::start(pane, Arc::clone(code), name, args, typed.size, held);
        }
    }
}
