//! Where a list's items come from.

use std::any::Any;
use std::borrow::Cow;
use std::fmt::Debug;
use std::sync::Arc;

use serde_json::{Value as Json, json};
use zeno_core::file_ref::FileRef;

use crate::JsonMap;
use crate::row::Row;

/// The items of one list, wherever they are. The source keeps them in order and filters them, and
/// only the few that are asked for leave it.
///
/// A source is made with something to call when there is a newer [`Shown`]. It is never called from
/// inside one of these, since whoever asks may hold a lock that it takes. Dropping the last
/// reference to a source ends whatever it runs, on another machine too.
pub trait ListSource: Debug + Send + Sync {
    /// Says what the screen needs, and returns at once. A new ask replaces one that is not
    /// answered yet, and asking for the same again changes nothing.
    fn ask(&self, asked: Asked);

    /// What the screen needs, as it was said last. None before that.
    fn asked(&self) -> Option<Asked>;

    /// The newest answer.
    fn shown(&self) -> Arc<Shown>;

    /// Reads again what the items were made from.
    fn reload(&self);

    /// Whether some window shows the list. A source that looks for changes on a clock does so only
    /// meanwhile, and once when it is shown again. It counts as shown until this is called.
    fn on_screen(&self, _is_on_screen: bool) {}

    /// Whether [`ListSource::page`] has always answered by the time it returns.
    fn pages_at_once(&self) -> bool {
        false
    }

    /// Reads items without changing what the screen asked for. `done` is called at most once, from
    /// any thread, and can be called before this returns.
    fn page(&self, asked: Asked, done: Paged) -> Ticket;
}

/// Stops the read it was given for when it is dropped, unless that has begun to answer.
pub type Ticket = Box<dyn Any + Send>;

pub type Paged = Box<dyn FnOnce(Result<Page, String>) + Send>;

/// Some of the items that hold `filter`, which is empty for all of them. The default asks for no
/// item, only for the counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asked {
    pub filter: String,
    /// Text that the items hold as well as `filter`, or empty. Only a [`ListSource::page`] has one,
    /// and its `filter` is not empty then.
    pub find: String,
    pub from: From,
    /// At most [`Asked::MOST`].
    pub count: usize,
}

impl Asked {
    pub const MOST: usize = 512;
}

/// Which items. Positions count the items that the filter leaves, from 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum From {
    Index(usize),
    /// Those on both sides of this item, or of where it would be.
    Around(Key),
    /// The last ones.
    End,
}

impl Default for From {
    fn default() -> From {
        From::Index(0)
    }
}

/// What a source has for the screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    /// What this answers, which can be older than the last thing asked.
    pub asked: Asked,
    pub state: State,
    pub page: Page,
    /// Changes when the keys of the items stop meaning what they did, as when a log is replaced
    /// and its line 500 is another line.
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// The items and the counts are what there is so far.
    Loading,
    Ready,
    /// The items are the last ones there were. The source loads again when the machine, which
    /// this names, is back.
    NotConnected(String),
    /// Why there are none.
    Failed(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Page {
    /// How many items there are, and how many of them the filter leaves.
    pub total: usize,
    pub matching: usize,
    /// The position of the first of `items`.
    pub from: usize,
    pub items: Vec<Item>,
    /// Where the item is that [`From::Around`] asked for. None when the source cannot say.
    pub at: Option<At>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct At {
    pub index: usize,
    /// False when the item is gone or the filter hides it, and `index` is where it would be. That
    /// can be one past the last.
    pub exact: bool,
}

impl Page {
    /// The page asked for, of `total` items or of those at the positions in `found`. `place` says
    /// where the item of a key is, or would be, and whether it is there.
    pub fn of(
        total: usize,
        found: Option<&[usize]>,
        asked: &Asked,
        place: impl Fn(&Key) -> Option<(usize, bool)>,
        item: impl Fn(usize) -> Item,
    ) -> Page {
        let matching = found.map_or(total, <[usize]>::len);
        let count = asked.count.min(Asked::MOST);
        let last_page = matching.saturating_sub(count);
        let (from, at) = match &asked.from {
            From::Index(index) => (*index, None),
            From::End => (last_page, None),
            From::Around(key) => {
                let at = place(key).map(|(position, is_there)| {
                    match found.map(|found| found.binary_search(&position)) {
                        None => At { index: position, exact: is_there },
                        Some(Ok(index)) => At { index, exact: is_there },
                        Some(Err(index)) => At { index, exact: false },
                    }
                });
                (at.map_or(0, |at| at.index.saturating_sub(count / 2)), at)
            }
        };
        let from = from.min(last_page);
        let positions = from..matching.min(from + count);
        let items = positions.map(|index| item(found.map_or(index, |found| found[index])));
        Page { total, matching, from, items: items.collect(), at }
    }

    /// The item at a position, when it is among these.
    pub fn item(&self, index: usize) -> Option<&Item> {
        self.items.get(index.checked_sub(self.from)?)
    }
}

/// What tells an item from the others of its list, and what a field that follows the list holds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Number(i64),
    Text(String),
    File(FileRef),
}

impl Key {
    /// None for a value that no item can have as its key.
    pub fn from_json(value: &Json) -> Option<Key> {
        match value {
            Json::Number(number) => number.as_i64().map(Key::Number),
            Json::String(text) => Some(Key::Text(text.clone())),
            Json::Object(_) => serde_json::from_value(value.clone()).ok().map(Key::File),
            Json::Null | Json::Bool(_) | Json::Array(_) => None,
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            Key::Number(number) => json!(number),
            Key::Text(text) => json!(text),
            Key::File(file) => serde_json::to_value(file).unwrap_or_default(),
        }
    }

    /// The key as a filter reads it, which for a file is its path.
    pub(crate) fn text(&self) -> Cow<'_, str> {
        match self {
            Key::Number(number) => number.to_string().into(),
            Key::Text(text) => text.into(),
            Key::File(file) => file.path.as_str().into(),
        }
    }
}

/// One item of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// An entry of a directory.
    Entry { file: FileRef, name: String, modified_at_ms: Option<u64> },
    /// A line of a file. `cut` when the line is longer than its `text`.
    Line { number: i64, text: String, cut: bool },
    /// What a type gave.
    Given { key: Key, value: Arc<JsonMap> },
    /// What a type gave with its row.
    Made(Arc<Made>),
}

/// An item whose row its type made already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub key: Key,
    pub row: Row,
    /// What a filter searches. Without it, the key.
    pub text: Option<String>,
    /// The item as other panes see it. Without it, its key and its text.
    pub value: Option<Arc<JsonMap>>,
}

impl Made {
    /// What a filter searches.
    pub(crate) fn text(&self) -> Cow<'_, str> {
        self.text.as_deref().map_or_else(|| self.key.text(), Cow::Borrowed)
    }
}

impl Item {
    pub fn key(&self) -> Key {
        match self {
            Item::Entry { file, .. } => Key::File(file.clone()),
            Item::Line { number, .. } => Key::Number(*number),
            Item::Given { key, .. } => key.clone(),
            Item::Made(made) => made.key.clone(),
        }
    }

    /// Whether this is the item with `key`. It costs less than taking the item's own.
    pub fn is(&self, key: &Key) -> bool {
        match (self, key) {
            (Item::Entry { file, .. }, Key::File(key)) => file == key,
            (Item::Line { number, .. }, Key::Number(key)) => number == key,
            (Item::Given { key: own, .. }, key) => own == key,
            (Item::Made(made), key) => made.key == *key,
            (Item::Entry { .. } | Item::Line { .. }, _) => false,
        }
    }

    /// The row that came with the item.
    pub fn made_row(&self) -> Option<&Row> {
        match self {
            Item::Made(made) => Some(&made.row),
            Item::Entry { .. } | Item::Line { .. } | Item::Given { .. } => None,
        }
    }

    /// The item as the type's code and other panes see it.
    pub fn to_json(&self) -> Json {
        match self {
            Item::Entry { file, name, modified_at_ms } => json!({
                "file": Key::File(file.clone()).to_json(),
                "name": name,
                "directory": file.kind == Some(zeno_core::file_ref::FileKind::Directory),
                "size_bytes": file.size_bytes,
                "modified_at_ms": modified_at_ms,
            }),
            Item::Line { number, text, cut } => {
                json!({ "number": number, "text": text, "cut": cut })
            }
            Item::Given { value, .. } => Json::Object(JsonMap::clone(value)),
            Item::Made(made) => match &made.value {
                Some(value) => Json::Object(JsonMap::clone(value)),
                None => json!({ "key": made.key.to_json(), "text": made.text() }),
            },
        }
    }
}
