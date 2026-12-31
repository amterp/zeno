//! What happened in a pane whose type has code, kept so that whoever asks later misses nothing
//! (`docs/pane-types.md`, section 8).
//!
//! Every change to a field and every event takes the next number. A revision is that number
//! after a word drawn when the pane's view was made, so one from before a restart is recognized
//! as such and not read as a place in this history.

use std::collections::{BTreeMap, VecDeque};

use serde_json::Value as Json;
use zeno_api as api;

use crate::pane_view::{Emitted, JsonMap};

/// How many events a pane keeps, and how many bytes their names and values may take.
const EVENTS: usize = 256;
const EVENTS_BYTES: usize = 1024 * 1024;

#[derive(Debug)]
pub(crate) struct History {
    start: String,
    /// The number of the last thing that happened.
    last: u64,
    /// When each field last changed.
    changed: BTreeMap<String, u64>,
    events: VecDeque<Kept>,
    events_bytes: usize,
    /// The number of the newest event that was let go. Nothing is known of those up to it.
    let_go: u64,
    /// The number of the last thing that [`History::news`] gave.
    told: u64,
}

#[derive(Debug)]
struct Kept {
    number: u64,
    event: Emitted,
    bytes: usize,
}

/// One thing that happened, with the pane's revision once it had.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Happened {
    pub(crate) revision: String,
    pub(crate) what: What,
}

impl Happened {
    /// This, as the API tells of it for the pane called `pane`.
    pub(crate) fn told_of(self, pane: &str) -> api::PaneTypeEvent {
        use api::pane_type_event::What as Told;
        let what = match self.what {
            What::Field(field) => Told::Field(field),
            What::Event(Emitted { name, value }) => {
                let value = api::Value::try_from(&Json::Object(value)).ok();
                Told::Event(api::TypeEvent { name, value })
            }
        };
        api::PaneTypeEvent { pane: pane.to_string(), revision: self.revision, what: Some(what) }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum What {
    Event(Emitted),
    /// The field of this name has a new value, or none.
    Field(String),
}

/// What a look at the history finds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Look {
    Happened(Happened),
    /// Nothing yet. Asking again after `revision` misses nothing.
    Nothing {
        revision: String,
    },
    /// Something may have happened that is no longer known. Whoever asks reads the fields again
    /// and goes on from `revision`.
    Missed {
        revision: String,
    },
}

impl History {
    pub(crate) fn new() -> History {
        History {
            start: format!("{:016x}", crate::api::draw_epoch()),
            last: 0,
            changed: BTreeMap::new(),
            events: VecDeque::new(),
            events_bytes: 0,
            let_go: 0,
            told: 0,
        }
    }

    pub(crate) fn revision(&self) -> String {
        self.at(self.last)
    }

    fn at(&self, number: u64) -> String {
        format!("{}.{number}", self.start)
    }

    fn next(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Takes in the fields that differ between `before` and `now`, in the order of their names.
    pub(crate) fn fields_changed(&mut self, before: &JsonMap, now: &JsonMap) {
        let gone = before.keys().filter(|name| !now.contains_key(*name));
        let new = now.iter().filter(|(name, value)| before.get(*name) != Some(value));
        let mut names: Vec<&String> = gone.chain(new.map(|(name, _)| name)).collect();
        names.sort_unstable();
        for name in names {
            let number = self.next();
            self.changed.insert(name.clone(), number);
        }
    }

    pub(crate) fn emitted(&mut self, event: Emitted) {
        let number = self.next();
        let bytes = event.name.len() + event.size_bytes();
        self.events_bytes += bytes;
        self.events.push_back(Kept { number, event, bytes });
        while self.events.len() > EVENTS || self.events_bytes > EVENTS_BYTES {
            let Some(oldest) = self.events.pop_front() else { break };
            self.events_bytes -= oldest.bytes;
            self.let_go = oldest.number;
        }
    }

    /// What happened since this was last called, for those who follow the pane.
    pub(crate) fn news(&mut self) -> Vec<Happened> {
        let mut news = Vec::new();
        while let Some((number, what)) = self.first_after(self.told, None) {
            self.told = number;
            news.push(Happened { revision: self.at(number), what });
        }
        news
    }

    /// The first thing after the revision `after` that is called `name`, or that is called
    /// anything. `is_field` says that the name is a field's.
    #[cfg_attr(not(test), expect(dead_code, reason = "no command waits for one yet"))]
    pub(crate) fn since(&self, after: &str, name: Option<&str>, is_field: bool) -> Look {
        let after = after
            .split_once('.')
            .filter(|(start, _)| *start == self.start)
            .and_then(|(_, number)| number.parse::<u64>().ok())
            .filter(|number| *number <= self.last);
        // A field's last change is never let go.
        let Some(after) = after.filter(|after| is_field || *after >= self.let_go) else {
            return Look::Missed { revision: self.revision() };
        };
        match self.first_after(after, name) {
            Some((number, what)) => Look::Happened(Happened { revision: self.at(number), what }),
            None => Look::Nothing { revision: self.revision() },
        }
    }

    fn first_after(&self, after: u64, name: Option<&str>) -> Option<(u64, What)> {
        let called = |known: &str| name.is_none_or(|name| name == known);
        let mut events = self.events.iter();
        let event = events.find(|kept| kept.number > after && called(&kept.event.name));
        let changed = self.changed.iter();
        let changed = changed.filter(|(field, number)| **number > after && called(field));
        let field = changed.min_by_key(|(_, number)| **number);
        match (event, field) {
            (Some(kept), field) if field.is_none_or(|(_, number)| kept.number < *number) => {
                Some((kept.number, What::Event(kept.event.clone())))
            }
            (_, field) => field.map(|(field, number)| (*number, What::Field(field.clone()))),
        }
    }
}

impl Emitted {
    fn size_bytes(&self) -> usize {
        Json::Object(self.value.clone()).to_string().len()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn map(value: Json) -> JsonMap {
        serde_json::from_value(value).unwrap()
    }

    fn event(name: &str, value: Json) -> Emitted {
        Emitted { name: name.into(), value: map(value) }
    }

    fn names(history: &History, after: &str, name: Option<&str>, is_field: bool) -> Vec<String> {
        let mut after = after.to_string();
        let mut names = Vec::new();
        while let Look::Happened(Happened { revision, what }) =
            history.since(&after, name, is_field)
        {
            names.push(match what {
                What::Event(event) => format!("event {}", event.name),
                What::Field(field) => format!("field {field}"),
            });
            after = revision;
        }
        names
    }

    #[test]
    fn what_happened_is_told_in_order_and_once() {
        let mut history = History::new();
        let start = history.revision();
        history.fields_changed(&map(json!({ "a": 1, "z": 1 })), &map(json!({ "b": 2, "z": 1 })));
        history.emitted(event("opened", json!({ "file": "x" })));
        history.fields_changed(&map(json!({ "b": 2 })), &map(json!({ "b": 3 })));
        history.emitted(event("closed", json!({})));
        // A field that changed twice is told of at its last change.
        let all = ["field a", "event opened", "field b", "event closed"];
        assert_eq!(names(&history, &start, None, false), all);
        assert_eq!(names(&history, &start, Some("opened"), false), ["event opened"]);
        assert_eq!(names(&history, &start, Some("b"), true), ["field b"]);
        assert_eq!(history.news().len(), all.len());
        history.emitted(event("closed", json!({})));
        assert_eq!(history.news().len(), 1, "the rest was given already");
        let now = history.revision();
        assert_eq!(history.since(&now, None, false), Look::Nothing { revision: now });
    }

    #[test]
    fn a_revision_that_reaches_back_too_far_says_that_something_was_missed() {
        let mut history = History::new();
        let start = history.revision();
        history.fields_changed(&map(json!({})), &map(json!({ "a": 1 })));
        for number in 0..=EVENTS {
            history.emitted(event("ticked", json!({ "number": number })));
        }
        let missed = Look::Missed { revision: history.revision() };
        assert_eq!(history.since(&start, None, false), missed);
        assert_eq!(names(&history, &start, Some("a"), true), ["field a"], "a field is known");
        for other in ["0badc0de.1", "nonsense", &format!("{}.9999", history.start)] {
            assert_eq!(history.since(other, None, false), missed, "{other}");
        }
    }

    #[test]
    fn large_events_push_out_older_ones() {
        let mut history = History::new();
        let start = history.revision();
        let half = "x".repeat(EVENTS_BYTES / 2);
        history.emitted(event("one", json!({ "text": half })));
        let one = history.revision();
        history.emitted(event("two", json!({ "text": half })));
        assert_eq!(names(&history, &one, None, false), ["event two"]);
        assert!(matches!(history.since(&start, None, false), Look::Missed { .. }));
    }
}
