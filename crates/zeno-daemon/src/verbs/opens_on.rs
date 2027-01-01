//! The machine a new pane of a type opens on when its caller names none (`docs/pane-types.md`,
//! section 11).

use serde::Deserialize;
use serde_json::Value as Json;
use zeno_core::file_ref::FileRef;
use zeno_core::plugin_action::ActionRunOn;
use zeno_daemon_proto as proto;
use zeno_lua::command::ParamType;
use zeno_lua::declaration::Declaration;
use zeno_lua::host::{Intent, JsonMap, NewPaneType};

use crate::messages;
use crate::session::{Reply, Shared};
use crate::work::{Place, place_of, place_of_link};

/// The workstation for a type that asks for it, and otherwise the machine that every file the pane
/// is made with is on. `None` leaves it where a pane of no type would open.
fn opens_on(shared: &Shared, typed: &NewPaneType) -> Option<Place> {
    let known = shared.lock().type_named(typed.name.as_deref()?)?;
    let declaration = known.declaration?;
    match declaration.run_on {
        ActionRunOn::Workstation => workstation(shared),
        ActionRunOn::Pane => {
            let mut places = files(&declaration, &typed.args).map(|file| place_of(shared, &file));
            let first = places.next()?;
            places.all(|place| place.daemon == first.daemon).then_some(first)
        }
    }
}

fn workstation(shared: &Shared) -> Option<Place> {
    let is_this = shared.lock().workspace().is_some();
    if is_this {
        return Some(Place::this(shared));
    }
    messages::human_home_elsewhere(shared).map(|link| place_of_link(shared, &link))
}

fn files(declaration: &Declaration, args: &JsonMap) -> impl Iterator<Item = FileRef> {
    let takes_files = declaration.args.iter().filter(|param| param.kind == ParamType::File);
    let given = takes_files.filter_map(|param| args.get(&param.name));
    let each = given.flat_map(|value| match value {
        Json::Array(files) => files.as_slice(),
        file => std::slice::from_ref(file),
    });
    each.filter_map(|file| FileRef::deserialize(file).ok())
}

/// The machine named for a new pane, or else the one its type opens on, by its daemon's identity. A
/// helper is made on its parent's machine whatever its type says.
pub(crate) fn machine_for(
    shared: &Shared,
    named: Option<&String>,
    helper_of: Option<&String>,
    typed: &NewPaneType,
) -> Option<String> {
    let is_said = |said: &&String| !said.is_empty();
    if let Some(named) = named.filter(is_said) {
        return Some(named.clone());
    }
    let is_helper = helper_of.is_some_and(|parent| !parent.is_empty());
    opens_on(shared, typed).filter(|_| !is_helper).map(|place| place.daemon)
}

/// `intent`, with a new pane's machine filled in where its type decides that.
pub(super) fn placed(shared: &Shared, mut intent: Intent) -> Intent {
    if let Intent::New { machine, helper_of, typed, .. } = &mut intent {
        *machine = machine_for(shared, machine.as_ref(), helper_of.as_ref(), typed);
    }
    intent
}

pub(crate) fn answer(shared: &Shared, asked: proto::TypeOpensOn) -> Reply {
    let unusable = shared.lock().why_no_pane_of(&asked.r#type);
    if let Some(why) = unusable {
        return Reply::refused(why);
    }
    let typed = match NewPaneType::read(Some(asked.r#type), &asked.args_json) {
        Ok(typed) => typed,
        Err(why) => return Reply::refused(why),
    };
    let opens_on = opens_on(shared, &typed).map_or_else(proto::OpensOn::default, |place| {
        let is_this = place.daemon == shared.api.source().daemon;
        proto::OpensOn { daemon: place.daemon, machine: place.name, is_this }
    });
    Reply { detail: Some(Box::new(proto::answer::Detail::OpensOn(opens_on))), ..Reply::done() }
}
