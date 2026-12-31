//! A list whose items its type gives.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value as Json;
use zeno_core::diagnostics::poison;

use crate::JsonMap;
use crate::source::{Asked, At, From, Item, Key, ListSource, Page, Paged, Shown, State, Ticket};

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

/// Every answer is ready at once. Whoever changes the items knows it, so there is nothing to call
/// when they change.
#[derive(Debug)]
pub struct MemoryList {
    of: ListOf,
    held: Mutex<Held>,
}

/// What a list held at some moment, for undoing what a handler did to it. Taking one costs
/// nothing, and the items are copied only if they change while it is kept.
#[derive(Debug, Clone)]
pub struct Kept(Arc<Items>);

#[derive(Debug)]
struct Held {
    items: Arc<Items>,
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
}

impl MemoryList {
    pub fn new(of: ListOf) -> MemoryList {
        let asked = Asked { filter: String::new(), from: From::Index(0), count: 0 };
        let held = Held { items: Arc::default(), asked, shown: None, found: None };
        MemoryList { of, held: Mutex::new(held) }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        poison::lock(&self.held, "rows.list")
    }

    /// Replaces every item. An error leaves the list as it was.
    pub fn set(&self, values: Vec<JsonMap>) -> Result<(), String> {
        let mut held = self.held();
        let generation = held.items.generation + u64::from(self.of.key.is_none());
        let mut items = Items { given: true, generation, ..Items::default() };
        items.append(&self.of, values)?;
        held.change(Arc::new(items));
        Ok(())
    }

    /// Adds items at the end. An error leaves the list as it was.
    pub fn append(&self, values: Vec<JsonMap>) -> Result<(), String> {
        let mut held = self.held();
        let items = Arc::make_mut(&mut held.items);
        items.append(&self.of, values)?;
        items.given = true;
        held.shown = None;
        held.found = None;
        Ok(())
    }

    pub fn kept(&self) -> Kept {
        Kept(Arc::clone(&self.held().items))
    }

    pub fn put_back(&self, Kept(items): Kept) {
        self.held().change(items);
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

    /// Refuses items that could not be told from each other or from those with `keys`.
    fn check(&self, keys: &HashSet<Key>, values: &[JsonMap]) -> Result<(), String> {
        let mut seen = HashSet::new();
        for value in values {
            if let Some(key) = self.key_of(value)?
                && (keys.contains(&key) || !seen.insert(key.clone()))
            {
                return Err(format!("two items have the key {}", key.to_json()));
            }
        }
        Ok(())
    }

    fn holds(&self, item: &Item, lowercase: &str) -> bool {
        let Item::Given { value, .. } = item else { return false };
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
    fn append(&mut self, of: &ListOf, values: Vec<JsonMap>) -> Result<(), String> {
        of.check(&self.keys, &values)?;
        for value in values {
            self.arrived += 1;
            let key = match of.key_of(&value)? {
                Some(key) => {
                    self.keys.insert(key.clone());
                    key
                }
                None => Key::Number(self.arrived),
            };
            self.list.push_back(Item::Given { key, value: Arc::new(value) });
        }
        let over = of.max_items.map_or(0, |most| self.list.len().saturating_sub(most));
        for item in self.list.drain(..over) {
            self.keys.remove(&item.key());
        }
        Ok(())
    }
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
        if self.found.as_ref().is_none_or(|(filter, _)| *filter != asked.filter) {
            let wanted = asked.filter.to_lowercase();
            let items = self.items.list.iter().enumerate();
            let found = items.filter(|(_, item)| of.holds(item, &wanted)).map(|(at, _)| at);
            self.found = Some((asked.filter.clone(), found.collect()));
        }
        let found = self.found.as_ref().map(|(_, found)| found.as_slice());
        page(&self.items, found, asked)
    }
}

/// The page asked for, of all the items or of those at the positions in `found`.
fn page(items: &Items, found: Option<&[usize]>, asked: &Asked) -> Page {
    let total = items.list.len();
    let matching = found.map_or(total, <[usize]>::len);
    let count = asked.count.min(Asked::MOST);
    let last_page = matching.saturating_sub(count);
    let (from, at) = match &asked.from {
        From::Index(index) => (*index, None),
        From::End => (last_page, None),
        From::Around(key) => {
            let at = items.list.iter().position(|item| item.key() == *key);
            let at = at.map(|at| match found.map(|found| found.binary_search(&at)) {
                None => At { index: at, exact: true },
                Some(Ok(index)) => At { index, exact: true },
                Some(Err(index)) => At { index, exact: false },
            });
            (at.map_or(0, |at| at.index.saturating_sub(count / 2)), at)
        }
    };
    let from = from.min(last_page);
    let positions = from..matching.min(from + count);
    let position = |index| found.map_or(index, |found| found[index]);
    let items = positions.map(|index| items.list[position(index)].clone()).collect::<Vec<_>>();
    Page { total, matching, from, items, at }
}

impl ListSource for MemoryList {
    fn ask(&self, asked: Asked) {
        let mut held = self.held();
        if held.asked != asked {
            held.asked = asked;
            held.shown = None;
        }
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

    fn page(&self, asked: Asked, done: Paged) -> Ticket {
        let page = self.held().page(&self.of, &asked);
        done(Ok(page));
        Box::new(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn values(values: Json) -> Vec<JsonMap> {
        serde_json::from_value(values).unwrap()
    }

    fn numbered(max_items: Option<usize>) -> MemoryList {
        MemoryList::new(ListOf { key: None, text: Some("text".into()), max_items })
    }

    fn keys(list: &MemoryList, filter: &str, from: From, count: usize) -> Vec<Json> {
        list.ask(Asked { filter: filter.into(), from, count });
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
        let list = MemoryList::new(ListOf { key: Some("path".into()), ..ListOf::default() });
        list.set(values(json!([{ "path": "a" }]))).unwrap();
        let why = list.append(values(json!([{ "path": "b" }, { "path": "a" }]))).unwrap_err();
        assert_eq!(why, "two items have the key \"a\"");
        assert!(list.set(values(json!([{ "path": "c" }, { "path": "c" }]))).is_err());
        assert!(list.append(values(json!([{ "name": "d" }]))).unwrap_err().contains("`path`"));
        assert_eq!(keys(&list, "", From::Index(0), 10), ["a"]);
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
    fn a_filter_looks_for_a_file_by_its_path_in_either_case() {
        let list = MemoryList::new(ListOf { key: Some("file".into()), ..ListOf::default() });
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
