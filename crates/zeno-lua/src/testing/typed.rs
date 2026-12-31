//! Panes of the types that the plugin under test defines, each with its code running
//! (`docs/lua-plugins.md`, section 5.4).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Deserialize;
use zeno_core::diagnostics::poison;
use zeno_core::input::Chord;
use zeno_rows::Size;

use super::FixturePane;
use super::harness::Harness;
use crate::command::read_params;
use crate::host::{Json, JsonMap};
use crate::pane_code::{Behavior, Call, CallEnd, Sink, Told, Update};
use crate::pane_run::{PaneCode, TypeCode};
use crate::pane_type::whole_name;
use crate::runtime::{FirstCommand, PluginType};

/// The size of a pane that a test opens without one.
const SIZE: GivenSize = GivenSize { cols: 80, rows: 24 };

/// The daemon's side of one pane that a type's code runs in.
#[derive(Debug)]
pub(super) struct TypedPane {
    type_name: String,
    args: JsonMap,
    size: Size,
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
        size: Size,
        held: Held,
    ) -> TypedPane {
        let (fields, focus) = (held.fields.clone(), held.focus.clone());
        let shown = Arc::new(Shown(Mutex::new(held)));
        let code = of.start(pane, Arc::clone(&shown) as Arc<dyn Sink>);
        code.tell(Told::Open { args: args.clone(), fields, focus, size: Some(size) });
        TypedPane { type_name, args, size, of, code, shown }
    }

    fn end(&self) {
        self.shown.held().gone = true;
        self.code.tell(Told::Closing);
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
        let size: GivenSize = match given.remove("size") {
            Some(size) => serde_json::from_value(size)
                .map_err(|error| wrong(format!("`size` has `cols` and `rows`: {error}")))?,
            None => SIZE,
        };
        let Some(code) = found.code else {
            return Err(wrong(format!("`{name}` runs no code, so there is nothing to test")));
        };
        given.insert("type".to_string(), name.into());
        given.insert("content".to_string(), said.declaration.content.as_str().into());
        let pane = self.pane(&given)?;
        let held = Held { fields, ..Held::default() };
        let typed = TypedPane::start(&pane.id, code, name.to_string(), args, size.into(), held);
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

    /// Presses a key that the pane's type declares.
    pub(super) fn type_key(&mut self, reference: &str, chord: &str) -> Result<(), String> {
        let wrong = |why: String| format!("t.key: {why}");
        let pressed = Chord::parse(chord).map_err(wrong)?;
        let name = self.typed_pane("t.key", reference)?.type_name.clone();
        let declared = self.type_named(&name).and_then(|found| found.read).map_err(wrong)?;
        let keys = declared.declaration.keys;
        let Some(chord) = keys.into_iter().find(|key| Chord::parse(key) == Ok(pressed)) else {
            return Err(wrong(format!("`{name}` has no key `{chord}`")));
        };
        let typed = self.typed_pane("t.key", reference)?;
        // The person has read it.
        typed.shown.held().notice = None;
        typed.code.tell(Told::Key { chord });
        self.settle();
        Ok(())
    }

    pub(super) fn resize(&mut self, reference: &str, size: GivenSize) -> Result<(), String> {
        let typed = self.typed_pane("t.resize", reference)?;
        typed.size = size.into();
        typed.code.tell(Told::Resized(typed.size));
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
        let typed = self.typed_pane("t.view", reference)?;
        let held = typed.shown.held();
        Ok(serde_json::json!({
            "fields": held.fields,
            "focus": held.focus,
            "title": held.title,
            "notice": held.notice,
            "failed": held.failed,
            "events": held.events,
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
