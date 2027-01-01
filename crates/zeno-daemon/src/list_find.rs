//! Finding text in a list, among the items off the screen too, for the find bar over its pane.

use std::sync::{Weak, mpsc};
use std::time::Duration;

use zeno_daemon_proto::answer::Detail;
use zeno_daemon_proto::{LIST_FIND_TIMEOUT, ListFound, pane_request};
use zeno_rows::{Asked, From, Key, ListSource, Page};

use crate::clock;
use crate::pane_view::View;
use crate::session::{Reply, Shared};

/// How often a read that takes long looks whether anybody still waits for it.
const LOOKS_EVERY: Duration = Duration::from_millis(50);

/// The list of a pane that find searches.
#[derive(Debug)]
pub(crate) struct Searched {
    pub(crate) list: String,
    /// The list ends when its pane drops it, a search of it too.
    pub(crate) source: Weak<dyn ListSource>,
    pub(crate) filter: String,
    /// The item it is at: the selected one, or the first on screen.
    pub(crate) at: Option<Key>,
}

/// Counts the items that hold a text, and moves the list to one of them when asked to.
pub(crate) fn find(
    shared: &Shared,
    asked: &pane_request::FindInList,
    gone: &(dyn Fn() -> bool + Sync),
) -> Reply {
    let view = match shared.lock().find_pane(&asked.pane) {
        Ok(pane) => pane.view.clone(),
        Err(refused) => return refused,
    };
    let Some(view) = view else { return found(ListFound::default()) };
    let number = view.begin_find();
    let Some(searched) = view.searched() else { return found(ListFound::default()) };
    let list = Some(searched.list.clone());
    if asked.text.is_empty() {
        return found(ListFound { list, ..ListFound::default() });
    }
    let search = Search {
        searched,
        text: &asked.text,
        is_wanted: &|| !gone() && view.is_newest_find(number),
    };
    let done = match asked.forward {
        None => search.matching(From::Index(0), 0).map(|page| (page.matching, None)),
        Some(forward) => search.step(forward, asked.from, &view),
    };
    done.map_or_else(Reply::refused, |(matching, at)| {
        found(ListFound { list, matching: matching as u64, at: at.map(|at| at as u64) })
    })
}

fn found(found: ListFound) -> Reply {
    Reply { detail: Some(Box::new(Detail::ListFound(found))), ..Reply::done() }
}

struct Search<'a> {
    searched: Searched,
    text: &'a str,
    is_wanted: &'a dyn Fn() -> bool,
}

impl Search<'_> {
    /// Moves the list to the match after `from`, or to the one before it, round the ends. Gives how
    /// many matches there are and which one this is.
    fn step(
        &self,
        forward: bool,
        from: Option<u64>,
        view: &View,
    ) -> Result<(usize, Option<usize>), String> {
        let from = from.map(|from| usize::try_from(from).unwrap_or(usize::MAX));
        // None is before the first match.
        let wanted = match (from, &self.searched.at) {
            (Some(from), _) if forward => Some(from.saturating_add(1)),
            (Some(from), _) => from.checked_sub(1),
            (None, Some(key)) => {
                let at = self.matching(From::Around(key.clone()), 1)?.at;
                match at {
                    Some(at) if forward || at.exact => Some(at.index),
                    Some(at) => at.index.checked_sub(1),
                    None => forward.then_some(0),
                }
            }
            (None, None) => forward.then_some(0),
        };
        let mut page = self.matching(wanted.map_or(From::End, From::Index), 1)?;
        if wanted.is_some_and(|wanted| wanted >= page.matching) {
            page = self.matching(From::Index(0), 1)?;
        }
        let Some(item) = page.items.first() else { return Ok((page.matching, None)) };
        let filter = self.searched.filter.clone();
        let around =
            Asked { filter, from: From::Around(item.key()), count: 1, find: String::new() };
        // It can be gone by now, and then the list goes to where it was.
        if let Some(at) = self.read(around)?.at {
            view.reveal(&self.searched.list, at.index)?;
        }
        Ok((page.matching, Some(page.from)))
    }

    /// Some of the items that hold the text, of those the list's own filter leaves.
    fn matching(&self, from: From, count: usize) -> Result<Page, String> {
        let text = self.text.to_string();
        let filter = self.searched.filter.clone();
        let (filter, find) = if filter.is_empty() { (text, filter) } else { (filter, text) };
        self.read(Asked { filter, find, from, count })
    }

    fn read(&self, asked: Asked) -> Result<Page, String> {
        let (done, answered) = mpsc::channel();
        let source = self.searched.source.upgrade().ok_or("the pane no longer shows the list")?;
        let _reading = source.page(
            asked,
            Box::new(move |page| {
                let _ = done.send(page);
            }),
        );
        drop(source);
        let began = clock::machine_now();
        loop {
            match answered.recv_timeout(LOOKS_EVERY) {
                Ok(page) => return page,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("the list stopped the search".to_string());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if !(self.is_wanted)() {
                return Err("a newer search of the pane took its place".to_string());
            }
            if began.elapsed() >= LIST_FIND_TIMEOUT {
                return Err(format!("the list was not searched within {LIST_FIND_TIMEOUT:?}"));
            }
        }
    }
}
