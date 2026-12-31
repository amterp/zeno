//! Lists that the Lua code of a pane shows. What it holds is a handle: the items stay in Rust.

use std::sync::{Arc, Weak};

use mlua::{AnyUserData, Lua, UserData, Value};
use zeno_core::file_ref::FileRef;
use zeno_rows::ListSource;

use crate::crew::Lane;
use crate::host::FileList;
use crate::instance::Task;
use crate::pane_code::Told;
use crate::plugin::Shared;

/// How many lists of files one pane may have open.
pub(crate) const MOST_LISTS: usize = 16;

/// A list in Lua.
struct Source(Arc<dyn ListSource>);

impl UserData for Source {}

/// The lists of files that a pane opened and that something still holds.
#[derive(Default)]
pub(crate) struct Opened(Vec<Weak<dyn ListSource>>);

impl Opened {
    fn count(&mut self) -> usize {
        self.0.retain(|list| list.strong_count() > 0);
        self.0.len()
    }
}

pub(crate) fn source_value(lua: &Lua, source: Arc<dyn ListSource>) -> mlua::Result<Value> {
    lua.create_userdata(Source(source)).map(Value::UserData)
}

/// The list that a Lua value is. Err says what is wrong with another value.
#[expect(dead_code, reason = "a list in what a type draws takes its source with it")]
pub(crate) fn source_of(value: &Value) -> Result<Arc<dyn ListSource>, String> {
    let source = value.as_userdata().map(AnyUserData::borrow::<Source>);
    let Some(Ok(source)) = source else {
        return Err(format!(
            "a list's `source` is what `zeno.fs.open_list` or `zeno.fs.open_lines` gives, not a {}",
            value.type_name()
        ));
    };
    Ok(Arc::clone(&source.0))
}

/// Opens a list of files for the pane whose code runs.
pub(crate) fn open_list(
    lua: &Lua,
    shared: &Arc<Shared>,
    what: &str,
    file: &FileRef,
    of: FileList,
) -> mlua::Result<Value> {
    let wrong = |why: &str| mlua::Error::runtime(format!("{what}: {why}"));
    let Some(pane) = shared.pane() else {
        return Err(wrong("only a pane shows a list, so call it in a function of a pane's type"));
    };
    pane.check_may_change().map_err(|why| wrong(&why))?;
    if pane.lists().count() >= MOST_LISTS {
        // Lua keeps a list that nothing uses any more until it next collects garbage.
        lua.gc_collect()?;
        if pane.lists().count() >= MOST_LISTS {
            return Err(wrong(&format!(
                "the pane has {MOST_LISTS} lists open already: keep each in `view.scratch`, and \
                 open it again only for another file"
            )));
        }
    }
    let state = Arc::downgrade(shared);
    let wake = Box::new(move || {
        if let Some(state) = state.upgrade() {
            state.env.post(state.state_id(), Lane::Event, Task::Pane(Told::SourceChanged));
        }
    });
    let list = shared.env.host().open_list(shared.state_id(), file, of, wake);
    let list = list.map_err(|why| wrong(&why.worded().error.unwrap_or_default()))?;
    pane.lists().0.push(Arc::downgrade(&list));
    source_value(lua, list)
}
