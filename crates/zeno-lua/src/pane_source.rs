//! Lists that the Lua code of a pane shows. What it holds is a handle: the items stay in Rust.

use std::sync::{Arc, Weak};

use mlua::{AnyUserData, Function, Lua, MetaMethod, Table, UserData, UserDataRef, Value};
use zeno_core::file_ref::FileRef;
use zeno_rows::{Item, Kept, Key, ListOf, ListSource, MemoryList};

use crate::convert::lua_to_json;
use crate::host::{FileList, Json, JsonMap};
use crate::pane_run::{self, PaneShared};
use crate::pane_ui::{item_value, named};
use crate::plugin::{Shared, located};

/// How many lists of files one pane may have open.
pub(crate) const MOST_LISTS: usize = 16;

/// A list in Lua.
struct Source {
    list: Arc<dyn ListSource>,
    /// The same list, when the type gives it its items.
    given: Option<Arc<MemoryList>>,
}

/// The registry's name for the methods of a list.
const METHODS: &str = "pane.list_methods";

impl UserData for Source {
    fn add_methods<M: mlua::UserDataMethods<Source>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |lua, _, name: Value| {
            lua.named_registry_value::<Table>(METHODS)?.raw_get::<Value>(name)
        });
    }
}

impl Source {
    fn given(&self, method: &str) -> mlua::Result<&Arc<MemoryList>> {
        self.given.as_ref().ok_or_else(|| {
            mlua::Error::runtime(format!(
                "source:{method}: only a list made with `zeno.list` takes items, and this one \
                 reads them from files"
            ))
        })
    }

    /// The item with `key`. A list of files is asked nothing: it is looked for among the items
    /// that the pane has now.
    fn get(&self, key: &Key) -> Option<Item> {
        match &self.given {
            Some(given) => given.get(key),
            None => self.list.shown().page.items.iter().find(|item| item.key() == *key).cloned(),
        }
    }
}

/// Puts in the registry what a list can do.
pub(crate) fn register(lua: &Lua, pane: &Arc<PaneShared>) -> mlua::Result<()> {
    let methods = lua.create_table()?;
    methods.raw_set(
        "get",
        located(lua, |lua, (source, key): (UserDataRef<Source>, Value)| {
            let key = lua_to_json(&key).ok().as_ref().and_then(Key::from_json).ok_or_else(|| {
                mlua::Error::runtime(format!(
                    "source:get: an item's key is a string, a whole number or a file, and not {}",
                    named(&key)
                ))
            })?;
            source.get(&key).map_or(Ok(Value::Nil), |item| item_value(lua, &item))
        })?,
    )?;
    methods.raw_set("set", changes(lua, pane, "set", MemoryList::set)?)?;
    methods.raw_set("append", changes(lua, pane, "append", MemoryList::append)?)?;
    lua.set_named_registry_value(METHODS, methods)
}

fn changes(
    lua: &Lua,
    pane: &Arc<PaneShared>,
    method: &'static str,
    change: fn(&MemoryList, Vec<JsonMap>) -> Result<(), String>,
) -> mlua::Result<Function> {
    let pane = Arc::clone(pane);
    located(lua, move |_, (source, items): (UserDataRef<Source>, Value)| {
        let wrong = |why: String| mlua::Error::runtime(format!("source:{method}: {why}"));
        let given = source.given(method)?;
        pane.check_may_change().map_err(wrong)?;
        change(given, items_of(&items).map_err(wrong)?).map_err(wrong)
    })
}

fn items_of(given: &Value) -> Result<Vec<JsonMap>, String> {
    let Value::Table(list) = given else {
        return Err(format!("it takes a list of items, and was given {}", named(given)));
    };
    let item = |(at, item): (usize, Value)| match lua_to_json(&item) {
        Ok(Json::Object(item)) => Ok(item),
        // An empty table is an item with nothing in it.
        Ok(Json::Array(empty)) if empty.is_empty() => Ok(JsonMap::new()),
        Ok(_) => Err(format!(
            "an item is a table of names, and number {at} is {}: write {{ text = ... }}",
            named(&item)
        )),
        Err(held) => Err(format!("item {at} holds {held}")),
    };
    let count = list.raw_len();
    if let Some(name) = list.pairs::<Value, Value>().flatten().find_map(|(key, _)| match key {
        Value::Integer(at) if usize::try_from(at).is_ok_and(|at| (1..=count).contains(&at)) => None,
        key => Some(key),
    }) {
        let name = name.to_string().unwrap_or_default();
        return Err(format!("it takes a list of items, and this table has `{name}`"));
    }
    let items = (1..=count).map(|at| {
        let value = list.raw_get(at).map_err(|error| crate::runtime::describe(&error))?;
        item((at, value))
    });
    items.collect()
}

/// `zeno.list`: a list whose items the type gives.
pub(crate) fn list(lua: &Lua, shared: &Shared, given: &Value) -> mlua::Result<Value> {
    let wrong = |why: &str| mlua::Error::runtime(format!("zeno.list: {why}"));
    let Some(pane) = shared.pane() else {
        return Err(wrong("only a pane shows a list, so call it in a function of a pane's type"));
    };
    pane.check_may_change().map_err(|why| wrong(&why))?;
    let of = list_of(given).map_err(|why| wrong(&why))?;
    let list = Arc::new(MemoryList::new(of, pane.room.clone()));
    pane.lists().given.push(Arc::downgrade(&list));
    let source = Source { list: Arc::clone(&list) as _, given: Some(list) };
    lua.create_userdata(source).map(Value::UserData)
}

fn list_of(given: &Value) -> Result<ListOf, String> {
    const KNOWN: [&str; 3] = ["key", "text", "max_items"];
    let options = match given {
        Value::Nil => return Ok(ListOf::default()),
        Value::Table(options) => options,
        other => {
            return Err(format!("it takes a table of options, and was given {}", named(other)));
        }
    };
    let mut of = ListOf::default();
    for pair in options.pairs::<Value, Value>() {
        let (name, value) = pair.map_err(|error| crate::runtime::describe(&error))?;
        let name = name.to_string().unwrap_or_default();
        match (name.as_str(), &value) {
            ("key", Value::String(part)) => of.key = Some(part.to_string_lossy()),
            ("text", Value::String(part)) => of.text = Some(part.to_string_lossy()),
            ("key" | "text", other) => {
                return Err(format!(
                    "`{name}` is the name of a part of an item, and not {}",
                    named(other)
                ));
            }
            ("max_items", other) => {
                let most = other.as_integer().and_then(|most| usize::try_from(most).ok());
                let most = most.filter(|most| *most > 0);
                of.max_items = Some(most.ok_or("`max_items` is a whole number, 1 or more")?);
            }
            (unknown, _) => {
                let meant = zeno_core::config::closest(unknown, &KNOWN)
                    .map_or_else(String::new, |it| format!(" Did you mean `{it}`?"));
                let known = KNOWN.join(", ");
                return Err(format!(
                    "it has no option `{unknown}`, and takes only {known}.{meant}"
                ));
            }
        }
    }
    Ok(of)
}

/// The lists of a pane that something still holds.
#[derive(Default)]
pub(crate) struct Lists {
    /// Those of files.
    opened: Vec<Weak<dyn ListSource>>,
    /// Those whose items the type gives.
    given: Vec<Weak<MemoryList>>,
}

/// What the lists that a type gives their items held at some moment.
pub(crate) struct KeptLists(Vec<(Arc<MemoryList>, Kept)>);

impl Lists {
    fn count_opened(&mut self) -> usize {
        self.opened.retain(|list| list.strong_count() > 0);
        self.opened.len()
    }

    pub(crate) fn kept(&mut self) -> KeptLists {
        self.given.retain(|list| list.strong_count() > 0);
        let lists = self.given.iter().filter_map(Weak::upgrade);
        KeptLists(lists.map(|list| (Arc::clone(&list), list.kept())).collect())
    }
}

impl KeptLists {
    pub(crate) fn put_back(self) {
        for (list, kept) in self.0 {
            list.put_back(kept);
        }
    }
}

pub(crate) fn source_value(lua: &Lua, source: Arc<dyn ListSource>) -> mlua::Result<Value> {
    lua.create_userdata(Source { list: source, given: None }).map(Value::UserData)
}

/// The list that a Lua value is. Err says what is wrong with another value.
pub(crate) fn source_of(value: &Value) -> Result<Arc<dyn ListSource>, String> {
    let source = value.as_userdata().map(AnyUserData::borrow::<Source>);
    let Some(Ok(source)) = source else {
        return Err(format!(
            "`source` is what `zeno.list`, `zeno.fs.open_list` or `zeno.fs.open_lines` gives, and \
             was given {}",
            named(value)
        ));
    };
    Ok(Arc::clone(&source.list))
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
    if pane.lists().count_opened() >= MOST_LISTS {
        // Lua keeps a list that nothing uses any more until it next collects garbage.
        lua.gc_collect()?;
        if pane.lists().count_opened() >= MOST_LISTS {
            return Err(wrong(&format!(
                "the pane has {MOST_LISTS} lists open already: keep each in `view.scratch`, and \
                 open it again only for another file"
            )));
        }
    }
    let state = Arc::downgrade(shared);
    let wake = Box::new(move || {
        if let Some(state) = state.upgrade() {
            pane_run::source_changed(&state);
        }
    });
    let list = shared.env.host().open_list(shared.state_id(), file, of, wake);
    let list = list.map_err(|why| wrong(&why.worded().error.unwrap_or_default()))?;
    pane.lists().opened.push(Arc::downgrade(&list));
    source_value(lua, list)
}
