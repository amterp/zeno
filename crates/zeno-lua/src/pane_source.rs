//! Lists that the Lua code of a pane shows. What it holds is a handle: the items stay in Rust.

use std::sync::{Arc, Weak};

use mlua::{
    AnyUserData, Function, Lua, MetaMethod, MultiValue, Table, UserData, UserDataRef, Value,
};
use zeno_core::file_ref::FileRef;
use zeno_rows::{Asked, From, Item, Kept, Key, ListOf, ListSource, MemoryList, Page};

use crate::convert::lua_to_json;
use crate::given::GivenTable;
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
            lua.named_registry_value::<Table>(METHODS)?.get::<Value>(name)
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
            None => self.list.shown().page.items.iter().find(|item| item.is(key)).cloned(),
        }
    }
}

/// Puts in the registry what a list can do, and in `raw` for the prelude to have some of it wait.
pub(crate) fn register(
    lua: &Lua,
    raw: &Table,
    shared: &Arc<Shared>,
    pane: &Arc<PaneShared>,
) -> mlua::Result<()> {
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
    methods.raw_set("items", items_method(lua, shared)?)?;
    methods.raw_set("set", changes(lua, pane, "set", MemoryList::set)?)?;
    methods.raw_set("append", changes(lua, pane, "append", MemoryList::append)?)?;
    raw.set("list_methods", &methods)?;
    lua.set_named_registry_value(METHODS, methods)
}

/// `source:items(from, count)`: some of the items that the list's filter leaves. A list of files
/// may have to read them, so a job waits for those.
fn items_method(lua: &Lua, shared: &Arc<Shared>) -> mlua::Result<Function> {
    const WHAT: &str = "source:items";
    const COUNT: usize = 100;
    let shared = Arc::clone(shared);
    located(lua, move |lua, (source, from, count): (UserDataRef<Source>, Value, Value)| {
        let number = |name: &str, given: &Value, without: usize, most: usize| {
            let number = match given {
                Value::Nil => Some(without),
                given => given.as_integer().and_then(|number| usize::try_from(number).ok()),
            };
            number.filter(|number| (1..=most).contains(number)).ok_or_else(|| {
                let most = if most == usize::MAX { String::new() } else { format!(" to {most}") };
                let least = if most.is_empty() { "1 or more" } else { "1" };
                mlua::Error::runtime(format!("{WHAT}: `{name}` is a whole number, {least}{most}"))
            })
        };
        let from = number("from", &from, 1, usize::MAX)?;
        let count = number("count", &count, COUNT, Asked::MOST)?;
        let filter = source.list.shown().asked.filter.clone();
        let asked = Asked { filter, from: From::Index(from - 1), count, ..Asked::default() };
        if let Some(given) = &source.given {
            return page_values(lua, Ok(given.read(&asked)), from - 1);
        }
        let wait = shared.begin_wait(lua, WHAT)?;
        let list = Arc::clone(&source.list);
        shared.send(move |shared| read_page(shared, wait, &list, asked, from - 1))?;
        Ok(MultiValue::from_iter([Value::Boolean(true)]))
    })
}

/// Reads items of a list of files for the job that waits for them.
fn read_page(
    shared: &Arc<Shared>,
    wait: u64,
    list: &Arc<dyn ListSource>,
    asked: Asked,
    first: usize,
) {
    // The read is held by the state it answers, so it may not hold the state.
    let this = Arc::downgrade(shared);
    let done = Box::new(move |page: Result<Page, String>| {
        if let Some(this) = this.upgrade() {
            this.answer_wait(wait, Box::new(move |lua| page_values(lua, page, first)));
        }
    });
    let ticket = list.page(asked, done);
    if let Some(pane) = shared.pane() {
        pane.waits().add_page(wait, ticket);
    }
}

/// The items of a page from position `first` on. A page near the end starts before what was asked
/// for, so that it fills a screen.
fn page_values(lua: &Lua, page: Result<Page, String>, first: usize) -> mlua::Result<MultiValue> {
    Ok(match page {
        Ok(page) => {
            let before = first.saturating_sub(page.from);
            let items = page.items.iter().skip(before).map(|item| item_value(lua, item));
            let items = items.collect::<mlua::Result<Vec<_>>>()?;
            MultiValue::from_iter([Value::Table(lua.create_sequence_from(items)?)])
        }
        Err(why) => MultiValue::from_iter([Value::Nil, Value::String(lua.create_string(why)?)]),
    })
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
        change(given, items_of(given, &items).map_err(wrong)?).map_err(wrong)
    })
}

/// The items that `value` has for the list `given`. Many of them may be one table, which takes
/// little of Lua's memory and would be copied for each, so they are counted on the way.
fn items_of(given: &MemoryList, value: &Value) -> Result<Vec<JsonMap>, String> {
    let Value::Table(list) = value else {
        return Err(format!("it takes a list of items, and was given {}", named(value)));
    };
    let list = GivenTable::of(list);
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
    let count = list.len();
    if let Some(name) = list.pairs::<Value, Value>().flatten().find_map(|(key, _)| match key {
        Value::Integer(at) if usize::try_from(at).is_ok_and(|at| (1..=count).contains(&at)) => None,
        key => Some(key),
    }) {
        let name = name.to_string().unwrap_or_default();
        return Err(format!("it takes a list of items, and this table has `{name}`"));
    }
    let mut given_bytes = 0;
    let items = (1..=count).map(|at| {
        let value = list.get(at).map_err(|error| crate::runtime::describe(&error))?;
        let item = item((at, value))?;
        given_bytes = given.given_bytes(given_bytes, &item)?;
        Ok(item)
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
    for pair in GivenTable::of(options).pairs::<Value, Value>() {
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
pub(crate) struct KeptLists {
    given: Vec<(Arc<MemoryList>, Kept)>,
    /// What those of files were asked, since a handler may have asked for something else.
    opened: Vec<(Arc<dyn ListSource>, Asked)>,
}

impl Lists {
    fn count_opened(&mut self) -> usize {
        self.opened.retain(|list| list.strong_count() > 0);
        self.opened.len()
    }

    pub(crate) fn kept(&mut self) -> KeptLists {
        self.given.retain(|list| list.strong_count() > 0);
        let lists = self.given.iter().filter_map(Weak::upgrade);
        let given = lists.map(|list| (Arc::clone(&list), list.kept())).collect();
        let opened = self.opened.iter().filter_map(Weak::upgrade);
        let opened = opened.filter_map(|list| Some((Arc::clone(&list), list.asked()?))).collect();
        KeptLists { given, opened }
    }
}

impl KeptLists {
    pub(crate) fn put_back(self) {
        for (list, kept) in self.given {
            list.put_back(kept);
        }
        for (list, asked) in self.opened {
            list.ask(asked);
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

/// The list for a program's lines that a Lua value is.
pub(crate) fn lines_list(value: &Value) -> Result<Arc<MemoryList>, String> {
    let source = value.as_userdata().map(AnyUserData::borrow::<Source>);
    let list = source.and_then(Result::ok).and_then(|source| source.given.clone());
    let list = list.ok_or_else(|| {
        format!("into is a list from `zeno.list`, and was given {}", named(value))
    })?;
    if !list.numbers_items() {
        return Err(
            "into takes a list without a `key`, since a program may print a line twice".into()
        );
    }
    Ok(list)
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
    let list = shared.env.host().open_list(shared.identity(), shared.state_id(), file, of, wake);
    let list = list.map_err(|why| wrong(&why.worded().error.unwrap_or_default()))?;
    pane.lists().opened.push(Arc::downgrade(&list));
    source_value(lua, list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crew::StateId;
    use crate::host::{Host, PluginIdentity};
    use crate::testing::RecordingHost;

    /// No piece shows the list any more, so nothing would ask it for that again.
    #[test]
    fn what_a_list_of_files_was_asked_last_outlives_an_undo() {
        let host = RecordingHost::default();
        let wake = Box::new(|| ());
        let file = FileRef { path: "/".to_string(), ..FileRef::default() };
        let list = host
            .open_list(
                &PluginIdentity::for_test(),
                StateId::for_test(1),
                &file,
                FileList::Entries,
                wake,
            )
            .unwrap();
        let asked = |filter: &str| Asked { filter: filter.to_string(), ..Asked::default() };
        list.ask(asked("a"));
        host.hold_list_answers(true);
        list.ask(asked("b"));

        let mut lists = Lists { opened: vec![Arc::downgrade(&list)], given: Vec::new() };
        let kept = lists.kept();
        kept.put_back();
        host.hold_list_answers(false);
        assert_eq!(list.shown().asked, asked("b"));

        let kept = lists.kept();
        list.ask(asked("c"));
        kept.put_back();
        assert_eq!(list.shown().asked, asked("b"));
    }
}
