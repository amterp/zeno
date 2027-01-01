//! A list whose items stay in the program.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt::{self, Debug};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use serde_json::{Value as Json, json};
use zeno_core::diagnostics::poison;
use zeno_rows::{Asked, From, Item, JsonMap, ListSource, Page, Paged, Shown, State, Ticket};

use crate::driver::Wake;
use crate::message::Answer;

/// Has at most one ask for the screen on its way. A newer one waits here, and only the newest, so
/// a program that answers in order never falls behind a held key.
#[derive(Debug)]
pub(crate) struct AskedList {
    held: Arc<Mutex<Held>>,
    wake: Wake,
}

#[derive(Debug)]
struct Held {
    /// What the screen needs now.
    wanted: Asked,
    /// The program was not told of `wanted` yet, or is to read its items again.
    is_new: bool,
    reload: bool,
    /// The number of the last ask for the screen, and what it asked.
    screen: Option<(u64, Asked)>,
    /// That one has no answer yet.
    is_unanswered: bool,
    shown: Arc<Shown>,
    /// The reads for others than the screen that the program was not told of, and those it was, by
    /// the number of the message.
    reads: VecDeque<Read>,
    told: BTreeMap<u64, Read>,
    /// How many reads there have been.
    count: u64,
}

struct Read {
    /// Tells the read from the others of its list.
    id: u64,
    asked: Asked,
    done: Paged,
}

impl Debug for Read {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        to.debug_struct("Read")
            .field("id", &self.id)
            .field("asked", &self.asked)
            .finish_non_exhaustive()
    }
}

/// Whose ask a page answered.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answered {
    /// The screen's, so that the list has other items to show.
    Screen,
    /// That of somebody who reads the list.
    Read,
}

impl AskedList {
    pub(crate) fn new(wake: Wake) -> AskedList {
        let shown = Shown {
            asked: Asked::default(),
            state: State::Loading,
            page: Page::default(),
            generation: 0,
        };
        let held = Held {
            wanted: Asked::default(),
            is_new: false,
            reload: false,
            screen: None,
            is_unanswered: false,
            shown: Arc::new(shown),
            reads: VecDeque::new(),
            told: BTreeMap::new(),
            count: 0,
        };
        AskedList { held: Arc::new(Mutex::new(held)), wake }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        lock(&self.held)
    }

    /// The next `ask` to tell the program, as the message with this number.
    pub(crate) fn next_ask(&self, seq: u64, source: &str) -> Option<JsonMap> {
        let mut held = self.held();
        if held.is_new && !held.is_unanswered {
            let asked = held.wanted.clone();
            let mut message = message(source, &asked, true);
            if std::mem::take(&mut held.reload) {
                message.insert("reload".into(), true.into());
            }
            held.is_new = false;
            held.is_unanswered = true;
            held.screen = Some((seq, asked));
            return Some(message);
        }
        let read = held.reads.pop_front()?;
        let message = message(source, &read.asked, false);
        held.told.insert(seq, read);
        Some(message)
    }

    /// Whether the message with this number was an ask of this list that may still be answered.
    pub(crate) fn asked(&self, seq: u64) -> bool {
        let held = self.held();
        held.told.contains_key(&seq)
            || held.screen.as_ref().is_some_and(|(screen, _)| *screen == seq)
    }

    /// Takes the answer to an ask of this list. An error is one of the program.
    pub(crate) fn answer(
        &self,
        seq: u64,
        answer: Result<Answer, String>,
    ) -> Result<Answered, String> {
        let mut held = self.held();
        let screen = held.screen.as_ref().filter(|(screen, _)| *screen == seq);
        if let Some((_, asked)) = screen {
            let (shown, wrong) = held.shown_after(asked.clone(), answer);
            held.shown = Arc::new(shown);
            held.is_unanswered = false;
            return wrong.map_or(Ok(Answered::Screen), Err);
        }
        let Some(read) = held.told.remove(&seq) else { return Ok(Answered::Read) };
        let answer = answer.and_then(|answer| answer.checked(&read.asked));
        let wrong = answer.as_ref().err().cloned();
        let page = match answer {
            Ok(Answer { state: State::Loading, .. }) => {
                held.told.insert(seq, read);
                return Ok(Answered::Read);
            }
            Ok(Answer { state: State::Ready, page, .. }) => Ok(page),
            Ok(Answer { state: State::NotConnected(machine), .. }) => {
                Err(format!("{machine} is not connected"))
            }
            Ok(Answer { state: State::Failed(why), .. }) | Err(why) => Err(why),
        };
        // Whoever waits may hold a lock that asking this list something takes.
        drop(held);
        (read.done)(page);
        wrong.map_or(Ok(Answered::Read), Err)
    }

    /// Has the list say what is wrong in place of its items.
    pub(crate) fn fail(&self, wrong: &str) {
        let mut held = self.held();
        let (shown, _) = held.shown_after(held.shown.asked.clone(), Err(wrong.to_string()));
        held.shown = Arc::new(shown);
    }

    /// Has everybody who reads the list hear that nothing more comes.
    pub(crate) fn end(&self, why: &str) {
        let mut held = self.held();
        let told = std::mem::take(&mut held.told).into_values();
        let reads: Vec<Read> = std::mem::take(&mut held.reads).into_iter().chain(told).collect();
        drop(held);
        for read in reads {
            (read.done)(Err(why.to_string()));
        }
    }
}

impl Held {
    /// What the list shows once `answer` has come for `asked`, and what is wrong with the answer.
    fn shown_after(&self, asked: Asked, answer: Result<Answer, String>) -> (Shown, Option<String>) {
        let generation = self.shown.generation;
        match answer.and_then(|answer| answer.checked(&asked)) {
            Ok(Answer { state, page, generation: now }) => {
                (Shown { asked, state, page, generation: now.unwrap_or(generation) }, None)
            }
            Err(wrong) => {
                let state = State::Failed(wrong.clone());
                (Shown { asked, state, page: Page::default(), generation }, Some(wrong))
            }
        }
    }
}

impl Answer {
    /// The answer, if it can be one to `asked`.
    fn checked(self, asked: &Asked) -> Result<Answer, String> {
        let Page { total, matching, from, items, at } = &self.page;
        if items.len() > asked.count {
            return Err(format!("`items` has {}, and {} were asked for", items.len(), asked.count));
        }
        let ends = from.checked_add(items.len());
        if matching > total || ends.is_none_or(|ends| ends > *matching) {
            return Err(format!(
                "`from` is {from} with {} `items`, `matching` is {matching} and `total` is {total}: \
                 the items end at `matching` or before, and that is at most `total`",
                items.len()
            ));
        }
        if at.is_none() && self.state == State::Ready && matches!(asked.from, From::Around(_)) {
            return Err("`at` is missing, which says where the item of `around` is".to_string());
        }
        let mut keys = HashSet::new();
        if let Some(twice) = items.iter().map(Item::key).find(|key| !keys.insert(key.clone())) {
            return Err(format!("two of `items` have the key {}", twice.to_json()));
        }
        Ok(self)
    }
}

fn message(source: &str, asked: &Asked, is_for_screen: bool) -> JsonMap {
    let Asked { filter, find, from, count } = asked;
    let from = match from {
        From::Index(index) => json!({ "index": index }),
        From::Around(key) => json!({ "around": key.to_json() }),
        From::End => json!({ "end": true }),
    };
    let mut message = JsonMap::from_iter([
        ("type".to_string(), Json::from("ask")),
        ("source".to_string(), source.into()),
        ("filter".to_string(), filter.as_str().into()),
        ("from".to_string(), from),
        ("count".to_string(), (*count).into()),
        ("screen".to_string(), is_for_screen.into()),
    ]);
    if !find.is_empty() {
        message.insert("find".to_string(), find.as_str().into());
    }
    message
}

fn lock(held: &Mutex<Held>) -> MutexGuard<'_, Held> {
    poison::lock(held, "pane_program.list")
}

impl ListSource for AskedList {
    fn ask(&self, asked: Asked) {
        let mut held = self.held();
        if held.wanted != asked {
            held.is_new = true;
            held.wanted = asked;
        }
    }

    fn asked(&self) -> Option<Asked> {
        Some(self.held().wanted.clone())
    }

    fn shown(&self) -> Arc<Shown> {
        Arc::clone(&self.held().shown)
    }

    fn reload(&self) {
        let mut held = self.held();
        // A list that was never drawn has asked for nothing that could be read again.
        if held.screen.is_some() || held.is_new {
            held.is_new = true;
            held.reload = true;
        }
    }

    fn page(&self, asked: Asked, done: Paged) -> Ticket {
        let mut held = self.held();
        held.count += 1;
        let id = held.count;
        let asked = Asked { count: asked.count.min(Asked::MOST), ..asked };
        held.reads.push_back(Read { id, asked, done });
        drop(held);
        (self.wake.0)();
        Box::new(Stops { id, held: Arc::downgrade(&self.held) })
    }
}

/// Ends a read when it is dropped.
struct Stops {
    id: u64,
    held: Weak<Mutex<Held>>,
}

impl Drop for Stops {
    fn drop(&mut self) {
        let Some(held) = self.held.upgrade() else { return };
        let mut held = lock(&held);
        held.reads.retain(|read| read.id != self.id);
        held.told.retain(|_, read| read.id != self.id);
    }
}
