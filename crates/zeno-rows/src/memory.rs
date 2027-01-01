//! A list whose items its type gives.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value as Json;
use zeno_core::diagnostics::poison;

use crate::JsonMap;
use crate::row::{Row, file_bytes};
use crate::source::{Asked, Item, Key, ListSource, Made, Page, Paged, Shown, State, Ticket};

/// How a type describes the items it will give.
#[derive(Debug, Clone, Default)]
pub struct ListOf {
    /// The part of an item that tells it from the others. Without one, items are numbered from 1
    /// in the order they arrive.
    pub key: Option<String>,
    /// The part of an item that a filter searches. Without one it is the key.
    pub text: Option<String>,
    /// The oldest items go when there are more.
    pub max_items: Option<usize>,
}

/// What the lists of one pane may hold between them. Copies share one count.
#[derive(Debug, Clone)]
pub struct Room(Arc<Counted>);

#[derive(Debug)]
struct Counted {
    limit_bytes: usize,
    used_bytes: AtomicUsize,
}

impl Default for Room {
    fn default() -> Room {
        Room::new(Room::DEFAULT_BYTES)
    }
}

const MIB: usize = 1024 * 1024;

impl Room {
    pub const DEFAULT_BYTES: usize = 64 * 1024 * 1024;

    pub fn new(limit_bytes: usize) -> Room {
        Room(Arc::new(Counted { limit_bytes, used_bytes: AtomicUsize::new(0) }))
    }

    /// Has a list that held `was_bytes` hold `bytes`, or refuses to when that is more than there
    /// is room for and more than it held.
    fn change(&self, was_bytes: usize, bytes: usize) -> Result<(), String> {
        let Counted { limit_bytes, used_bytes } = &*self.0;
        let after = |used: usize| used.saturating_sub(was_bytes).saturating_add(bytes);
        let fits = |used| bytes <= was_bytes || after(used) <= *limit_bytes;
        let changed = used_bytes.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
            fits(used).then(|| after(used))
        });
        changed.map(drop).map_err(|used| {
            format!(
                "the pane's lists would hold {} MiB, and `pane_lists_mib` under `[plugins]` \
                 allows {}",
                after(used).div_ceil(MIB),
                limit_bytes / MIB
            )
        })
    }

    /// Has a list that held `was_bytes` hold what it held before, for which there was room.
    fn put_back(&self, was_bytes: usize, bytes: usize) {
        self.0.used_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.0.used_bytes.fetch_sub(was_bytes, Ordering::Relaxed);
    }
}

/// Every answer is ready at once. Whoever changes the items knows it, so there is nothing to call
/// when they change.
#[derive(Debug)]
pub struct MemoryList {
    of: ListOf,
    room: Room,
    held: Mutex<Held>,
}

/// What a list held and was asked at some moment, for undoing what a handler did to it. Taking one
/// costs nothing, and the items are copied only if they change while it is kept.
#[derive(Debug, Clone)]
pub struct Kept {
    items: Arc<Items>,
    max_items: Option<usize>,
    asked: Asked,
}

#[derive(Debug)]
struct Held {
    items: Arc<Items>,
    /// The oldest items go when there are more.
    max_items: Option<usize>,
    asked: Asked,
    /// None when the items or what is asked changed since it was made.
    shown: Option<Arc<Shown>>,
    /// The positions of the items that hold a filter, and that filter.
    found: Option<(String, Vec<usize>)>,
}

#[derive(Debug, Clone, Default)]
struct Items {
    list: VecDeque<Item>,
    /// The keys, when the items name them. Numbers cannot repeat.
    keys: HashSet<Key>,
    /// How many arrived since the list was last set.
    arrived: i64,
    /// False until the type first gives any, which can be none.
    given: bool,
    generation: u64,
    /// About how much memory the items take.
    size_bytes: usize,
}

impl MemoryList {
    /// An empty list whose items go in `room`, with those of the pane's other lists.
    pub fn new(of: ListOf, room: Room) -> MemoryList {
        let asked = Asked::default();
        let max_items = of.max_items;
        let held = Held { items: Arc::default(), max_items, asked, shown: None, found: None };
        MemoryList { of, room, held: Mutex::new(held) }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        poison::lock(&self.held, "rows.list")
    }

    /// Replaces every item. An error leaves the list as it was.
    pub fn set(&self, values: Vec<JsonMap>) -> Result<(), String> {
        self.replace(self.of.given(0, values)?)
    }

    /// The same for items that have their rows. The list was made with a `key`.
    pub fn set_made(&self, made: Vec<Made>) -> Result<(), String> {
        self.replace(made.into_iter().map(|made| Item::Made(Arc::new(made))).collect())
    }

    fn replace(&self, new: Vec<Item>) -> Result<(), String> {
        let mut held = self.held();
        let generation = held.items.generation + u64::from(self.of.key.is_none());
        let mut items = Items { given: true, generation, ..Items::default() };
        self.add(&mut items, held.items.size_bytes, new, held.max_items)?;
        held.change(Arc::new(items));
        Ok(())
    }

    /// Some of its items, as [`ListSource::page`] gives them.
    pub fn read(&self, asked: &Asked) -> Page {
        self.held().page(&self.of, asked)
    }

    /// How much there is once `value` is added to `given_bytes` that one call gives. Err when that is
    /// more than all lists of the pane may hold, so that whoever reads the items can stop.
    pub fn given_bytes(&self, given_bytes: usize, value: &JsonMap) -> Result<usize, String> {
        let limit_bytes = self.room.0.limit_bytes;
        let given_bytes = given_bytes + size_of::<Item>() + fields_bytes(value);
        if given_bytes <= limit_bytes {
            return Ok(given_bytes);
        }
        Err(format!(
            "these items take more than the {} MiB that `pane_lists_mib` under `[plugins]` allows",
            limit_bytes / MIB
        ))
    }

    /// Whether its items are numbered as they arrive, for want of a part that is their key.
    pub fn numbers_items(&self) -> bool {
        self.of.key.is_none()
    }

    /// Adds items at the end. An error leaves the list as it was.
    pub fn append(&self, values: Vec<JsonMap>) -> Result<(), String> {
        let held = self.held();
        let new = self.of.given(held.items.arrived, values)?;
        self.extend(held, new)
    }

    /// The same for items that have their rows. The list was made with a `key`.
    pub fn append_made(&self, made: Vec<Made>) -> Result<(), String> {
        let new = made.into_iter().map(|made| Item::Made(Arc::new(made))).collect();
        self.extend(self.held(), new)
    }

    fn extend(&self, mut held: MutexGuard<'_, Held>, new: Vec<Item>) -> Result<(), String> {
        let max_items = held.max_items;
        let items = Arc::make_mut(&mut held.items);
        let was_bytes = items.size_bytes;
        self.add(items, was_bytes, new, max_items)?;
        items.given = true;
        held.shown = None;
        held.found = None;
        Ok(())
    }

    /// Adds `new` to `items`, which take the place of `was_bytes` of them. An error changes
    /// nothing.
    fn add(
        &self,
        items: &mut Items,
        was_bytes: usize,
        new: Vec<Item>,
        max_items: Option<usize>,
    ) -> Result<(), String> {
        // Numbers cannot repeat.
        let names_keys = self.of.key.is_some();
        if names_keys {
            items.check_keys(&new)?;
        }
        let (over, size_bytes) = items.after(max_items, &new);
        self.room.change(was_bytes, size_bytes)?;
        items.append(new, over, names_keys);
        items.size_bytes = size_bytes;
        Ok(())
    }

    /// The item with this key, whether or not a filter hides it.
    pub fn get(&self, key: &Key) -> Option<Item> {
        let items = Arc::clone(&self.held().items);
        items.position(key).map(|position| items.list[position].clone())
    }

    /// Changes how many items the list keeps.
    pub fn keep_at_most(&self, max_items: Option<usize>) {
        let mut held = self.held();
        held.max_items = max_items;
        let was_bytes = held.items.size_bytes;
        let (over, size_bytes) = held.items.after(max_items, &[]);
        if over > 0 {
            let items = Arc::make_mut(&mut held.items);
            items.append(Vec::new(), over, false);
            items.size_bytes = size_bytes;
            self.room.put_back(was_bytes, size_bytes);
            held.shown = None;
            held.found = None;
        }
    }

    pub fn kept(&self) -> Kept {
        let held = self.held();
        Kept {
            items: Arc::clone(&held.items),
            max_items: held.max_items,
            asked: held.asked.clone(),
        }
    }

    pub fn put_back(&self, Kept { items, max_items, asked }: Kept) {
        let mut held = self.held();
        held.max_items = max_items;
        held.asked = asked;
        self.room.put_back(held.items.size_bytes, items.size_bytes);
        held.change(items);
    }
}

impl Drop for MemoryList {
    fn drop(&mut self) {
        self.room.put_back(self.held().items.size_bytes, 0);
    }
}

impl ListOf {
    fn key_of(&self, value: &JsonMap) -> Result<Option<Key>, String> {
        let Some(name) = &self.key else { return Ok(None) };
        value.get(name).and_then(Key::from_json).map(Some).ok_or_else(|| {
            format!(
                "an item's `{name}`, which is its key, must be a string, a whole number or a file"
            )
        })
    }

    /// The items that `values` are, numbered after the last that `arrived` unless they name their
    /// keys.
    fn given(&self, arrived: i64, values: Vec<JsonMap>) -> Result<Vec<Item>, String> {
        let items = values.into_iter().zip(arrived + 1..).map(|(value, number)| {
            let key = self.key_of(&value)?.unwrap_or(Key::Number(number));
            Ok(Item::Given { key, value: Arc::new(value) })
        });
        items.collect()
    }

    fn holds(&self, item: &Item, lowercase: &str) -> bool {
        let value = match item {
            Item::Given { value, .. } => value,
            Item::Made(made) => return made.text().to_lowercase().contains(lowercase),
            Item::Entry { .. } | Item::Line { .. } => return false,
        };
        let text = self.text.as_ref().or(self.key.as_ref()).and_then(|name| value.get(name));
        match text {
            Some(Json::String(text)) => text.to_lowercase().contains(lowercase),
            Some(Json::Null) | None => false,
            Some(other) => {
                let text = match Key::from_json(other) {
                    Some(Key::File(file)) => file.path,
                    _ => other.to_string(),
                };
                text.to_lowercase().contains(lowercase)
            }
        }
    }
}

impl Items {
    fn position(&self, key: &Key) -> Option<usize> {
        if self.keys.is_empty() {
            // Numbered in turn, so each is as far from the first as its number.
            let (Key::Number(number), Key::Number(first)) = (key, self.list.front()?.key()) else {
                return None;
            };
            let position = usize::try_from(number.checked_sub(first)?).ok()?;
            return (position < self.list.len()).then_some(position);
        }
        self.list.iter().position(|item| item.is(key))
    }

    /// How many of the oldest go when `new` ones come, and how much memory the rest take.
    fn after(&self, max_items: Option<usize>, new: &[Item]) -> (usize, usize) {
        let count = self.list.len() + new.len();
        let over = max_items.map_or(0, |most| count.saturating_sub(most));
        let gone = self.list.iter().take(over).map(item_bytes);
        let new = new.iter().skip(over.saturating_sub(self.list.len()));
        let new = new.map(item_bytes);
        (over, self.size_bytes - gone.sum::<usize>() + new.sum::<usize>())
    }

    /// Refuses items that could not be told from each other or from those there are.
    fn check_keys(&self, new: &[Item]) -> Result<(), String> {
        let mut seen = HashSet::new();
        let mut keys = new.iter().map(Item::key);
        match keys.find(|key| self.keys.contains(key) || !seen.insert(key.clone())) {
            Some(twice) => Err(format!("two items have the key {}", twice.to_json())),
            None => Ok(()),
        }
    }

    /// Which of the items at `positions` hold a text.
    fn holding(
        &self,
        of: &ListOf,
        text: &str,
        positions: impl Iterator<Item = usize>,
    ) -> Vec<usize> {
        let lowercase = text.to_lowercase();
        positions.filter(|position| of.holds(&self.list[*position], &lowercase)).collect()
    }

    /// Adds items at the end, and drops as many as `over` says from the front.
    fn append(&mut self, new: Vec<Item>, over: usize, names_keys: bool) {
        for item in new {
            self.arrived += 1;
            if names_keys {
                self.keys.insert(item.key());
            }
            self.list.push_back(item);
        }
        for item in self.list.drain(..over) {
            self.keys.remove(&item.key());
        }
    }
}

/// About how much memory an item takes.
fn item_bytes(item: &Item) -> usize {
    let holds = match item {
        Item::Given { value, .. } => fields_bytes(value),
        Item::Made(made) => {
            let Made { key, row, text, value } = &**made;
            let key = match key {
                Key::File(file) => file_bytes(file),
                Key::Text(text) => text.len(),
                Key::Number(_) => 0,
            };
            let value = value.as_deref().map_or(0, fields_bytes);
            let text = text.as_ref().map_or(0, String::len);
            size_of::<Made>() - size_of::<Row>() + key + row.size_bytes() + text + value
        }
        Item::Entry { .. } | Item::Line { .. } => 0,
    };
    size_of::<Item>() + holds
}

fn fields_bytes(fields: &JsonMap) -> usize {
    let field = |(name, value): (&String, &Json)| size_of::<String>() + name.len() + bytes(value);
    fields.iter().map(field).sum()
}

pub(crate) fn bytes(value: &Json) -> usize {
    let holds = match value {
        Json::Null | Json::Bool(_) | Json::Number(_) => 0,
        Json::String(text) => text.len(),
        Json::Array(values) => values.iter().map(bytes).sum(),
        Json::Object(fields) => fields_bytes(fields),
    };
    size_of::<Json>() + holds
}

impl Held {
    fn change(&mut self, items: Arc<Items>) {
        self.items = items;
        self.shown = None;
        self.found = None;
    }

    fn page(&mut self, of: &ListOf, asked: &Asked) -> Page {
        if asked.filter.is_empty() {
            return page(&self.items, None, asked);
        }
        let items = &self.items;
        if self.found.as_ref().is_none_or(|(filter, _)| *filter != asked.filter) {
            let every = 0..items.list.len();
            self.found = Some((asked.filter.clone(), items.holding(of, &asked.filter, every)));
        }
        let found = self.found.as_ref().map(|(_, found)| found.as_slice()).unwrap_or_default();
        if asked.find.is_empty() {
            return page(items, Some(found), asked);
        }
        page(items, Some(&items.holding(of, &asked.find, found.iter().copied())), asked)
    }
}

fn page(items: &Items, found: Option<&[usize]>, asked: &Asked) -> Page {
    let place = |key: &Key| items.position(key).map(|position| (position, true));
    Page::of(items.list.len(), found, asked, place, |position| items.list[position].clone())
}

impl ListSource for MemoryList {
    fn ask(&self, asked: Asked) {
        let mut held = self.held();
        if held.asked != asked {
            held.asked = asked;
            held.shown = None;
        }
    }

    fn asked(&self) -> Option<Asked> {
        Some(self.held().asked.clone())
    }

    fn shown(&self) -> Arc<Shown> {
        let mut held = self.held();
        if let Some(shown) = &held.shown {
            return Arc::clone(shown);
        }
        let asked = held.asked.clone();
        let shown = Arc::new(Shown {
            page: held.page(&self.of, &asked),
            asked,
            state: if held.items.given { State::Ready } else { State::Loading },
            generation: held.items.generation,
        });
        held.shown = Some(Arc::clone(&shown));
        shown
    }

    fn reload(&self) {}

    fn pages_at_once(&self) -> bool {
        true
    }

    fn page(&self, asked: Asked, done: Paged) -> Ticket {
        done(Ok(self.read(&asked)));
        Box::new(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zeno_core::file_ref::FileRef;

    use super::*;
    use crate::row::Span;
    use crate::source::{At, From};

    fn values(values: Json) -> Vec<JsonMap> {
        serde_json::from_value(values).unwrap()
    }

    fn numbered(max_items: Option<usize>) -> MemoryList {
        MemoryList::new(ListOf { key: None, text: Some("text".into()), max_items }, Room::default())
    }

    fn keys(list: &MemoryList, filter: &str, from: From, count: usize) -> Vec<Json> {
        list.ask(Asked { filter: filter.into(), from, count, ..Asked::default() });
        list.shown().page.items.iter().map(|item| item.key().to_json()).collect()
    }

    #[test]
    fn items_without_a_key_are_numbered_as_they_arrive_and_the_oldest_go() {
        let list = numbered(Some(3));
        assert_eq!(list.shown().state, State::Loading, "nothing was given yet");
        list.set(values(json!([{ "text": "a" }, { "text": "b" }]))).unwrap();
        list.append(values(json!([{ "text": "c" }, { "text": "d" }]))).unwrap();
        assert_eq!(keys(&list, "", From::Index(0), 10), [2, 3, 4]);
        let shown = list.shown();
        assert_eq!((&shown.state, shown.page.total), (&State::Ready, 3));

        list.set(Vec::new()).unwrap();
        assert_ne!(list.shown().generation, shown.generation, "4 is another item from here on");
        assert_eq!(list.shown().state, State::Ready);
    }

    #[test]
    fn two_items_cannot_have_one_key_and_a_refused_change_changes_nothing() {
        let list = MemoryList::new(
            ListOf { key: Some("path".into()), ..ListOf::default() },
            Room::default(),
        );
        list.set(values(json!([{ "path": "a" }]))).unwrap();
        let why = list.append(values(json!([{ "path": "b" }, { "path": "a" }]))).unwrap_err();
        assert_eq!(why, "two items have the key \"a\"");
        assert!(list.set(values(json!([{ "path": "c" }, { "path": "c" }]))).is_err());
        assert!(list.append(values(json!([{ "name": "d" }]))).unwrap_err().contains("`path`"));
        assert_eq!(keys(&list, "", From::Index(0), 10), ["a"]);
    }

    #[test]
    fn the_lists_of_a_pane_share_its_room() {
        let room = Room::new(3 * 1024 * 1024);
        let list =
            |max_items| MemoryList::new(ListOf { max_items, ..ListOf::default() }, room.clone());
        let mebibyte = || values(json!([{ "text": "x".repeat(1024 * 1024) }]));
        let (log, other) = (list(Some(1)), list(None));
        for _ in 0..5 {
            log.append(mebibyte()).unwrap();
        }
        other.set(mebibyte()).unwrap();
        let before = other.kept();
        let why = other.append(mebibyte()).unwrap_err();
        assert!(why.contains("4 MiB") && why.contains("allows 3"), "{why}");
        assert_eq!(keys(&other, "", From::Index(0), 10), [1]);

        other.set(Vec::new()).unwrap();
        log.set(mebibyte()).unwrap();
        other.put_back(before);
        drop(log);
        other.append(mebibyte()).unwrap();
        assert!(other.append(mebibyte()).is_err(), "what was put back counts again");
    }

    #[test]
    fn the_links_and_files_of_a_row_take_room_too() {
        let long = "x".repeat(1024);
        let file = FileRef { path: format!("/{long}"), ..FileRef::default() };
        let span = Span { link: Some(long.clone()), file: Some(file.clone()), ..Span::default() };
        let row = Row {
            spans: vec![span.clone()],
            left: vec![span.clone()],
            right: vec![span],
            file: Some(file),
            link: Some(long),
            ..Row::default()
        };
        let item = Item::Made(Arc::new(Made { key: Key::Number(1), row, text: None, value: None }));
        assert!(item_bytes(&item) > 8 * 1024, "{}", item_bytes(&item));

        let long = "x".repeat(1024);
        let file = FileRef {
            machine: long.clone(),
            daemon: long,
            path: "/a".into(),
            ..FileRef::default()
        };
        let made = Made { key: Key::File(file), row: Row::default(), text: None, value: None };
        let item = Item::Made(Arc::new(made));
        assert!(item_bytes(&item) > 2 * 1024, "{}", item_bytes(&item));
    }

    #[test]
    fn a_page_is_around_an_item_or_where_the_filter_hides_it() {
        let list = numbered(None);
        let texts =
            ["one", "two", "TWO", "three", "two", "four"].map(|text| json!({ "text": text }));
        list.set(values(json!(texts))).unwrap();
        assert_eq!(keys(&list, "", From::Around(Key::Number(4)), 3), [3, 4, 5]);
        assert_eq!(list.shown().page.at, Some(At { index: 3, exact: true }));
        assert_eq!(keys(&list, "", From::End, 2), [5, 6]);

        assert_eq!(keys(&list, "two", From::Around(Key::Number(4)), 10), [2, 3, 5]);
        let page = list.shown().page.clone();
        assert_eq!((page.total, page.matching), (6, 3));
        assert_eq!(page.at, Some(At { index: 2, exact: false }), "between lines 3 and 5");
        keys(&list, "", From::Around(Key::Number(9)), 3);
        assert_eq!(list.shown().page.at, None);
    }

    #[test]
    fn a_text_is_found_among_the_items_that_the_filter_leaves() {
        let list = numbered(None);
        let texts = ["red pear", "red fig", "pear", "RED PEAR"].map(|text| json!({ "text": text }));
        list.set(values(json!(texts))).unwrap();
        keys(&list, "red", From::Index(0), 10);
        let shown = list.shown();
        let (done, page) = std::sync::mpsc::channel();
        let asked = Asked {
            filter: "red".into(),
            find: "Pear".into(),
            from: From::Around(Key::Number(2)),
            count: 10,
        };
        drop(list.page(asked, Box::new(move |page| done.send(page).unwrap())));
        let page = page.recv().unwrap().unwrap();
        let found: Vec<Json> = page.items.iter().map(|item| item.key().to_json()).collect();
        assert_eq!((found, page.matching), (vec![json!(1), json!(4)], 2));
        assert_eq!(page.at, Some(At { index: 1, exact: false }), "between the two");
        assert_eq!(list.shown(), shown, "the screen shows what it did");
    }

    #[test]
    fn a_filter_looks_for_a_file_by_its_path_in_either_case() {
        let list = MemoryList::new(
            ListOf { key: Some("file".into()), ..ListOf::default() },
            Room::default(),
        );
        let file = json!({ "daemon": "d1", "machine": "devenv", "path": "/srv/README.md" });
        list.set(values(json!([{ "file": file }]))).unwrap();
        let found = |filter| keys(&list, filter, From::Index(0), 10).len();
        assert_eq!((found("readme"), found("README"), found("devenv")), (1, 1, 0));
    }

    #[test]
    fn what_a_handler_did_to_a_list_is_undone() {
        let list = numbered(None);
        list.set(values(json!([{ "text": "a" }]))).unwrap();
        let kept = list.kept();
        list.append(values(json!([{ "text": "b" }]))).unwrap();
        list.set(values(json!([{ "text": "c" }, { "text": "d" }]))).unwrap();
        list.put_back(kept);
        assert_eq!(keys(&list, "", From::Index(0), 10), [1]);
        list.append(values(json!([{ "text": "b" }]))).unwrap();
        assert_eq!(keys(&list, "", From::Index(0), 10), [1, 2]);
    }
}
