//! Lists of a directory's entries or a file's lines, kept on the machine that has them.
//!
//! One thread keeps each list for as long as the stream it was asked for on: it reads and filters
//! in steps, and between two steps it hears what is wanted by now. Only a page of items leaves the
//! machine, and never a second one before the first was taken, so a slow link carries the newest
//! page and not those that were passed over.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fs::Metadata;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use prost::Message;
use zeno_core::diagnostics::poison;
use zeno_daemon_proto::work_answer::{Answer, ListShown};
use zeno_daemon_proto::work_list::Item;
use zeno_daemon_proto::work_list_ask::From;
use zeno_daemon_proto::work_request::OpenList;
use zeno_daemon_proto::{WorkAnswer, WorkList, WorkListAsk};
use zeno_lua::host::IoFailure;
use zeno_rows::Asked;

use super::bell::Bell;
use super::streams::{Cancel, Heard, Next, Stream};
use super::{failure, serve};
use crate::clock;
use crate::plugins::files;

mod asking;
mod directory;
mod filter;
mod lines;
mod matches;

use directory::Directory;
use filter::Filter;
use lines::{Lines, Now};
use matches::Matches;

/// How many lists one daemon may have here.
const MOST: usize = 64;
/// How much all of them may remember about what they list.
const MOST_INDEX_BYTES: usize = 64 << 20;
/// How long a list that is still being read goes between saying how far it is.
const TELLS_EVERY: Duration = Duration::from_millis(100);
const LINE_BYTES: usize = 16 << 10;
/// How old the time of a file or a directory has to be to tell that nothing changed since. Some
/// file systems count no finer than this, so a change right after a look can leave the time alone.
const SETTLED_AFTER: Duration = Duration::from_secs(2);
/// How many times longer than a look a list goes without the next one on a clock, so that a slow disk
/// or a very large directory is not looked at all the time.
const RESTS: u32 = 10;
/// Long lines are cut shorter on a page with many, so that it stays about this large.
const PAGE_BYTES: usize = 1 << 20;

/// How much each daemon that asks has listed here.
#[derive(Debug, Default)]
pub(super) struct Lists {
    askers: Mutex<HashMap<Arc<str>, Load>>,
}

#[derive(Debug, Default)]
struct Load {
    lists: usize,
    index_bytes: usize,
}

/// One list's part of its asker's load.
struct Share<'a> {
    lists: &'a Lists,
    asker: &'a Arc<str>,
    index_bytes: usize,
}

impl Lists {
    fn share<'a>(&'a self, asker: &'a Arc<str>) -> Option<Share<'a>> {
        let mut askers = poison::lock(&self.askers, "work.lists");
        let load = askers.entry(Arc::clone(asker)).or_default();
        if load.lists >= MOST {
            return None;
        }
        load.lists += 1;
        Some(Share { lists: self, asker, index_bytes: 0 })
    }

    /// Keeps the list that `stream` asks for until the stream is closed.
    pub(super) fn serve(&self, asker: &Arc<str>, list: OpenList, stream: Stream) {
        let path = match files::checked_path(&list.path, &serve::home()) {
            Ok(path) => path,
            Err(why) => return serve::answer(stream, &serve::failed(why)),
        };
        let Some(share) = self.share(asker) else {
            return serve::answer(stream, &serve::failed(IoFailure::new("far_limit")));
        };
        Keeper::new(path, list, stream, share).keep();
    }
}

impl Share<'_> {
    /// Says how much this list remembers now. Err when that is more than its asker may have, and
    /// then the list has to forget it.
    fn hold(&mut self, index_bytes: usize) -> Result<(), IoFailure> {
        let mut askers = poison::lock(&self.lists.askers, "work.lists");
        let load = askers.entry(Arc::clone(self.asker)).or_default();
        let all_bytes = load.index_bytes - self.index_bytes + index_bytes;
        if all_bytes > MOST_INDEX_BYTES {
            return Err(too_many());
        }
        load.index_bytes = all_bytes;
        self.index_bytes = index_bytes;
        Ok(())
    }
}

impl Drop for Share<'_> {
    fn drop(&mut self) {
        let mut askers = poison::lock(&self.lists.askers, "work.lists");
        if let Some(load) = askers.get_mut(self.asker) {
            load.lists -= 1;
            load.index_bytes -= self.index_bytes;
            if load.lists == 0 {
                askers.remove(self.asker);
            }
        }
    }
}

fn has_settled(metadata: &Metadata) -> bool {
    let age = metadata.modified().ok().and_then(|at| clock::machine_wall().duration_since(at).ok());
    age.is_some_and(|age| age >= SETTLED_AFTER)
}

fn too_many() -> IoFailure {
    let error = "It has too many items to list beside the other lists.".to_string();
    failure::said("too_large", error)
}

#[derive(Debug)]
enum Source {
    Directory(Directory),
    Lines(Lines),
}

#[expect(clippy::struct_excessive_bools, reason = "independent facts, one each")]
struct Keeper<'a> {
    path: PathBuf,
    source: Source,
    stream: Stream,
    share: Share<'a>,
    generation: u64,
    /// Which lines `generation` is of, until they were compared with those there are.
    mark: Vec<u8>,
    is_to_look: bool,
    looked_at: Instant,
    look_took: Duration,
    is_loaded: bool,
    failed: Option<IoFailure>,
    /// What the screen shows, and the filter it asked for.
    screen: Option<WorkListAsk>,
    filter: Option<Filter>,
    is_filtered: bool,
    /// What was looked for last beside the screen, since a search asks for page after page of it.
    beside: Vec<Beside>,
    /// Asked for beside the screen, oldest first.
    reads: VecDeque<WorkListAsk>,
    /// What the screen shows may be another page than the one sent last.
    is_changed: bool,
    /// A page beside the screen was sent last.
    is_screens_turn: bool,
    sent: Option<(ListShown, Vec<u8>)>,
    sent_at: Instant,
    sent_bytes: u64,
}

/// A text that was looked for beside the screen.
struct Beside {
    text: String,
    filter: Filter,
}

impl<'a> Keeper<'a> {
    fn new(path: PathBuf, list: OpenList, stream: Stream, share: Share<'a>) -> Keeper<'a> {
        let source = if list.lines {
            Source::Lines(Lines::new(path.clone()))
        } else {
            Source::Directory(Directory::new(path.clone()))
        };
        Keeper {
            path,
            source,
            stream,
            share,
            generation: list.generation,
            mark: list.mark,
            is_to_look: true,
            looked_at: clock::machine_now(),
            look_took: Duration::ZERO,
            is_loaded: false,
            failed: None,
            screen: None,
            filter: None,
            is_filtered: false,
            beside: Vec::new(),
            reads: VecDeque::new(),
            is_changed: false,
            is_screens_turn: false,
            sent: None,
            sent_at: clock::machine_now(),
            sent_bytes: 0,
        }
    }

    /// Reads and answers until nobody wants the list any more.
    fn keep(mut self) {
        let bell = Bell::ringing_for(&self.stream);
        while self.hear() {
            let has_more = self.work();
            self.tell();
            if !has_more {
                bell.wait(None);
            }
        }
    }

    /// Takes everything that was asked since. False once nobody wants the list.
    fn hear(&mut self) -> bool {
        loop {
            match self.stream.next(Some(clock::machine_now()), &Cancel::default()) {
                Next::Heard(Heard::ListAsk(ask)) => self.take(ask),
                Next::Heard(_) => {}
                Next::TimedOut | Next::Cancelled => return true,
                Next::Closed(_) => return false,
            }
        }
    }

    fn has_rested(&self) -> bool {
        self.is_settled() && self.looked_at.elapsed() >= self.look_took * RESTS
    }

    fn take(&mut self, ask: WorkListAsk) {
        self.is_to_look |= ask.reload || (ask.on_clock && self.has_rested());
        if ask.number == 0 {
            return;
        }
        if ask.beside_screen {
            return self.reads.push_back(ask);
        }
        if self.screen.as_ref().is_none_or(|screen| screen.filter != ask.filter) {
            self.filter = None;
            self.is_filtered = false;
            // The filter may be what failed.
            self.is_to_look |= self.failed.is_some();
            // That can only have made it less.
            let _ = self.hold();
        }
        self.screen = Some(ask);
        self.is_changed = true;
    }

    /// Forgets what the items were found to hold, since they are others now.
    fn filter_again(&mut self) {
        self.filter = None;
        self.is_filtered = false;
        self.beside.clear();
    }

    /// Reads and filters for one step, and says whether there is more to do.
    fn work(&mut self) -> bool {
        self.step().unwrap_or_else(|why| {
            self.fail(why);
            false
        })
    }

    fn fail(&mut self, why: IoFailure) {
        if let Source::Lines(lines) = &mut self.source {
            let mark = lines.mark();
            if !mark.is_empty() {
                self.mark = mark;
            }
            *lines = Lines::new(self.path.clone());
        } else {
            self.source = Source::Directory(Directory::new(self.path.clone()));
        }
        self.is_loaded = false;
        self.filter_again();
        self.failed = Some(why.worded());
        self.is_changed = true;
        let _ = self.share.hold(0);
    }

    fn step(&mut self) -> Result<bool, IoFailure> {
        if std::mem::take(&mut self.is_to_look) {
            self.failed = None;
            let began = clock::machine_now();
            let looked = self.look();
            self.looked_at = clock::machine_now();
            self.look_took = self.looked_at - began;
            self.is_changed |= looked?;
        }
        if self.failed.is_some() {
            return Ok(false);
        }
        if !self.is_loaded {
            if let Source::Lines(lines) = &mut self.source {
                self.is_loaded = lines.load()?;
            }
            self.is_changed = true;
            self.hold()?;
            if !self.is_loaded {
                return Ok(true);
            }
        }
        let text = self.screen.as_ref().map(|screen| screen.filter.as_str()).unwrap_or_default();
        if self.is_filtered || text.is_empty() {
            return Ok(false);
        }
        let filter = match &mut self.filter {
            Some(filter) => filter,
            none => none.insert(Filter::new(text)?),
        };
        self.is_filtered = self.source.filter(filter)?;
        self.is_changed = true;
        self.hold()?;
        Ok(!self.is_filtered)
    }

    /// Says whether there may be something else to show.
    fn look(&mut self) -> Result<bool, IoFailure> {
        match &mut self.source {
            Source::Directory(directory) => {
                let held_bytes = self.share.index_bytes;
                let hold = |index_bytes: usize| self.share.hold(index_bytes.max(held_bytes));
                if directory.look(hold)? {
                    self.filter_again();
                }
                self.is_loaded = true;
                self.hold()?;
            }
            Source::Lines(lines) => match lines.look()? {
                Now::Same => return Ok(false),
                Now::Longer => (self.is_loaded, self.is_filtered) = (false, false),
                Now::Again { other } => {
                    let mark = std::mem::take(&mut self.mark);
                    let is_other = other || (!mark.is_empty() && !lines.has_lines_of(&mark));
                    self.generation += u64::from(is_other);
                    self.is_loaded = false;
                    self.filter_again();
                }
            },
        }
        // The names may be the same, and the size or time of one another.
        Ok(true)
    }

    /// Says how much is remembered now. What was looked for beside the screen goes first when that
    /// is too much.
    fn hold(&mut self) -> Result<(), IoFailure> {
        let index_bytes = match &self.source {
            Source::Directory(directory) => directory.index_bytes(),
            Source::Lines(lines) => lines.index_bytes(),
        };
        let filter_bytes = self.filter.as_ref().map_or(0, |filter| filter.matches.size_bytes());
        let screen_bytes = index_bytes + filter_bytes;
        let beside = self.beside.iter().map(|beside| beside.filter.matches.size_bytes());
        let beside_bytes: usize = beside.sum();
        if beside_bytes > 0 && self.share.hold(screen_bytes + beside_bytes).is_ok() {
            return Ok(());
        }
        self.beside.clear();
        self.share.hold(screen_bytes)
    }

    /// Sends what there is to say, once the other end has taken all that was said before.
    fn tell(&mut self) {
        while self.stream.taken_bytes() == self.sent_bytes {
            // Neither keeps the other waiting, however often it is asked for.
            let is_screens_turn = std::mem::take(&mut self.is_screens_turn);
            let has_told =
                is_screens_turn && self.tell_screen() || self.tell_page() || self.tell_screen();
            if !has_told {
                return;
            }
        }
    }

    fn is_settled(&self) -> bool {
        self.is_loaded || self.failed.is_some()
    }

    /// Answers the oldest ask beside the screen. False when there is none to answer yet.
    fn tell_page(&mut self) -> bool {
        if !self.is_settled() {
            return false;
        }
        let Some(ask) = self.reads.pop_front() else { return false };
        let (shown, items) = self.shown(&ask, true);
        self.send(shown, &items);
        self.is_screens_turn = true;
        true
    }

    /// Answers the screen. False when it has nothing new to show yet.
    fn tell_screen(&mut self) -> bool {
        let Some(screen) = self.screen.clone().filter(|_| self.is_changed) else { return false };
        let is_ready = self.failed.is_some()
            || self.is_loaded && (self.is_filtered || screen.filter.is_empty());
        if !is_ready && self.sent_at.elapsed() < TELLS_EVERY {
            return false;
        }
        self.is_changed = false;
        let now = self.shown(&screen, is_ready);
        if self.sent.as_ref() != Some(&now) {
            self.send(now.0.clone(), &now.1);
            self.sent = Some(now);
        }
        true
    }

    fn send(&mut self, shown: ListShown, items: &[u8]) {
        self.stream.queue(items);
        self.sent_bytes += items.len() as u64;
        self.sent_at = clock::machine_now();
        self.stream.answer(WorkAnswer { answer: Some(Answer::ListShown(Box::new(shown))) });
    }

    /// The answer to an ask, and its items as they are sent.
    fn shown(&mut self, ask: &WorkListAsk, is_ready: bool) -> (ListShown, Vec<u8>) {
        let mut failed = self.failed.clone();
        if failed.is_none() {
            match self.look_beside(ask).and_then(|()| self.page(ask, is_ready)) {
                Ok((shown, items)) => return (shown, WorkList { items }.encode_to_vec()),
                Err(why) if ask.beside_screen => failed = Some(why.worded()),
                Err(why) => {
                    self.fail(why);
                    failed.clone_from(&self.failed);
                }
            }
        }
        let failure = failed.map(failure::to_wire);
        let generation = self.generation;
        let shown = ListShown {
            number: ask.number,
            ready: true,
            generation,
            failure,
            ..ListShown::default()
        };
        (shown, Vec::new())
    }

    /// Looks for the texts of an ask beside the screen, except for what the screen looks for too.
    fn look_beside(&mut self, ask: &WorkListAsk) -> Result<(), IoFailure> {
        if !ask.beside_screen {
            return Ok(());
        }
        let screens = self.screens_text().unwrap_or_default().to_string();
        let texts = [&ask.filter, &ask.find].into_iter();
        let texts: Vec<_> = texts.filter(|text| !text.is_empty() && **text != screens).collect();
        self.beside.retain(|beside| texts.contains(&&beside.text));
        for text in texts {
            let at = self.beside.iter().position(|beside| beside.text == *text);
            let mut beside = match at {
                Some(at) => self.beside.swap_remove(at),
                None => Beside { text: text.clone(), filter: Filter::new(text)? },
            };
            let mut is_all = false;
            while !is_all && !self.stream.is_closed() {
                is_all = self.source.filter(&mut beside.filter)?;
                self.beside.push(beside);
                self.hold()?;
                beside = self.beside.pop().ok_or_else(too_many)?;
            }
            self.beside.push(beside);
        }
        Ok(())
    }

    /// The filter of the screen, once it was looked for in every item.
    fn screens_text(&self) -> Option<&str> {
        let screen = self.screen.as_ref().filter(|_| self.is_filtered)?;
        Some(&screen.filter)
    }

    /// What holds everything that an ask looks for. None when it asks for every item.
    fn matches(&self, ask: &WorkListAsk) -> Option<Cow<'_, Matches>> {
        if ask.filter.is_empty() {
            return None;
        }
        let screens = self.filter.as_ref().map(|filter| &filter.matches);
        if !ask.beside_screen {
            // Until the filter was looked for, nothing is known to hold it.
            return Some(screens.map_or_else(Cow::default, Cow::Borrowed));
        }
        let is_asked = |text: &str| text == ask.filter || text == ask.find;
        let screens = screens.filter(|_| self.screens_text().is_some_and(is_asked));
        let beside = self.beside.iter().map(|beside| &beside.filter.matches);
        let mut all = screens.into_iter().chain(beside).map(Cow::Borrowed);
        let first = all.next().unwrap_or_default();
        Some(all.fold(first, |both, next| Cow::Owned(both.and(&next))))
    }

    /// The page that was asked for.
    fn page(&self, ask: &WorkListAsk, is_ready: bool) -> Result<(ListShown, Vec<Item>), IoFailure> {
        let matches = self.matches(ask);
        let matches = matches.as_deref();
        let total = self.source.total();
        let matching = matches.map_or(total, Matches::count);
        let count = usize::try_from(ask.count).unwrap_or(Asked::MOST).min(Asked::MOST);
        let last_page = matching.saturating_sub(count);
        let (from, at) = match &ask.from {
            Some(From::Index(index)) => (usize::try_from(*index).unwrap_or(usize::MAX), None),
            Some(From::End(_)) => (last_page, None),
            Some(From::Around(key)) => {
                let (item, is_there) = self.source.position(key);
                let index = matches.map_or(item, |matches| matches.before(item));
                let holds = matches.is_none_or(|matches| matches.holds(item));
                let at = (is_ready || is_there).then_some((index, is_there && holds));
                (index.saturating_sub(count / 2), at)
            }
            None => (0, None),
        };
        let from = from.min(last_page);
        let positions: Vec<usize> = match matches {
            Some(matches) => matches.from(from).take(count).collect(),
            None => (from..matching.min(from + count)).collect(),
        };
        let mark = match &self.source {
            Source::Lines(lines) if is_ready => lines.mark(),
            _ => Vec::new(),
        };
        let shown = ListShown {
            number: ask.number,
            ready: is_ready,
            total: total as u64,
            matching: matching as u64,
            from: from as u64,
            at: at.map(|(index, _)| index as u64),
            at_is_exact: at.is_some_and(|(_, is_exact)| is_exact),
            generation: self.generation,
            mark,
            failure: None,
        };
        Ok((shown, self.source.items(&positions)?))
    }
}

impl Source {
    fn total(&self) -> usize {
        match self {
            Source::Directory(directory) => directory.total(),
            Source::Lines(lines) => lines.total(),
        }
    }

    /// Looks for the filter in more of the items, and says whether that was all of them.
    fn filter(&self, filter: &mut Filter) -> Result<bool, IoFailure> {
        match self {
            Source::Directory(directory) => {
                directory.filter(filter);
                Ok(true)
            }
            Source::Lines(lines) => lines.filter(filter),
        }
    }

    /// Where an item is, or would be, among all of them, and whether it is there.
    fn position(&self, key: &zeno_daemon_proto::work_list_ask::Key) -> (usize, bool) {
        match self {
            Source::Directory(directory) => directory.position(&key.path, key.is_directory),
            Source::Lines(lines) => {
                let line = usize::try_from(key.line.saturating_sub(1)).unwrap_or(0);
                (line.min(lines.total()), line < lines.total())
            }
        }
    }

    fn items(&self, positions: &[usize]) -> Result<Vec<Item>, IoFailure> {
        match self {
            Source::Directory(directory) => Ok(directory.items(positions)),
            Source::Lines(lines) => {
                let most_bytes = (PAGE_BYTES / positions.len().max(1)).min(LINE_BYTES);
                lines.items(positions, most_bytes)
            }
        }
    }
}

/// A directory of a test's own.
#[cfg(test)]
struct Scratch(PathBuf);

#[cfg(test)]
impl Scratch {
    fn new(name: &str) -> Scratch {
        let name = format!("zeno-lists-{name}-{}", std::process::id());
        let directory = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&directory).unwrap();
        Scratch(directory)
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::Write as _;
    use std::thread;

    use zeno_daemon_proto::WorkFailure;

    use super::*;
    use crate::work::streams::tests::{End, ends, open, soon};

    fn asking(number: u64, filter: &str, beside_screen: bool) -> WorkListAsk {
        let filter = filter.to_string();
        WorkListAsk { number, filter, count: 5, beside_screen, ..WorkListAsk::default() }
    }

    /// A list of a file's lines, as its asker has it.
    struct Listed {
        lists: Arc<Lists>,
        asker: Arc<str>,
        stream: Stream,
        _ends: (End, End),
    }

    impl Listed {
        /// `others_bytes` is what the asker's other lists remember.
        fn open(path: &std::path::Path, others_bytes: usize) -> Listed {
            Listed::open_with(path, others_bytes, Vec::new())
        }

        /// `asks` are there before anything is read.
        fn open_with(
            path: &std::path::Path,
            others_bytes: usize,
            asks: Vec<WorkListAsk>,
        ) -> Listed {
            let (lists, asker) = (Arc::new(Lists::default()), Arc::from("asker"));
            let others = Load { lists: 1, index_bytes: others_bytes };
            lists.askers.lock().unwrap().insert(Arc::clone(&asker), others);
            let ends = ends(PAGE_BYTES);
            let (stream, taken) = open(&ends.0, &ends.1);
            let (keeps, for_whom) = (Arc::clone(&lists), Arc::clone(&asker));
            let (path, list) = (path.to_owned(), OpenList { lines: true, ..OpenList::default() });
            thread::spawn(move || {
                let share = keeps.share(&for_whom).unwrap();
                let mut keeper = Keeper::new(path, list, taken, share);
                for ask in asks {
                    keeper.take(ask);
                }
                keeper.keep();
            });
            Listed { lists, asker, stream, _ends: ends }
        }

        fn ask(&self, number: u64, filter: &str, beside_screen: bool) {
            self.stream.ask(asking(number, filter, beside_screen));
        }

        fn find(&self, number: u64, filter: &str, find: &str) {
            self.stream.ask(WorkListAsk {
                number,
                filter: filter.to_string(),
                find: find.to_string(),
                count: 5,
                beside_screen: true,
                ..WorkListAsk::default()
            });
        }

        /// The next answer, and how many items came with it.
        fn answer(&self) -> (ListShown, usize) {
            let mut items = Vec::new();
            loop {
                match self.stream.next(Some(soon()), &Cancel::default()) {
                    Next::Heard(Heard::Data(data)) => items.extend(data),
                    Next::Heard(Heard::Answer(WorkAnswer {
                        answer: Some(Answer::ListShown(shown)),
                    })) => {
                        let items = WorkList::decode(items.as_slice()).unwrap().items;
                        return (*shown, items.len());
                    }
                    other => panic!("the list said something else: {other:?}"),
                }
            }
        }

        fn ready(&self, number: u64) -> ListShown {
            loop {
                let (shown, _) = self.answer();
                if shown.number == number && shown.ready {
                    return shown;
                }
            }
        }

        fn index_bytes(&self) -> usize {
            self.lists.askers.lock().unwrap()[&self.asker].index_bytes
        }
    }

    fn thousand_lines(scratch: &Scratch) -> PathBuf {
        let path = scratch.0.join("log");
        fs::write(&path, "line 1\n".repeat(1000)).unwrap();
        path
    }

    #[test]
    fn nothing_holds_a_filter_until_it_was_looked_for() {
        let scratch = Scratch::new("loading");
        let path = scratch.0.join("log");
        fs::write(&path, "one\ntwo\n").unwrap();
        OpenOptions::new().write(true).open(&path).unwrap().set_len(1 << 30).unwrap();
        let list = Listed::open(&path, 0);
        list.ask(1, "absent", false);
        let (shown, items) = list.answer();
        assert!(!shown.ready, "the file was read before the list said anything");
        assert_eq!((shown.total, shown.matching, items), (3, 0, 0));
    }

    #[test]
    fn a_filter_that_is_cleared_counts_no_more() {
        let scratch = Scratch::new("cleared");
        let list = Listed::open(&thousand_lines(&scratch), 0);
        list.ask(1, "", false);
        list.ready(1);
        let without_bytes = list.index_bytes();
        list.ask(2, "1", false);
        assert_eq!(list.ready(2).matching, 1000);
        assert!(list.index_bytes() > without_bytes);
        list.ask(3, "", false);
        list.ready(3);
        assert_eq!(list.index_bytes(), without_bytes);
    }

    #[test]
    fn a_text_is_found_within_a_filter_whether_or_not_the_screen_has_it() {
        let scratch = Scratch::new("found");
        let path = scratch.0.join("log");
        fs::write(&path, "red pear\nred fig\npear\nRED PEAR").unwrap();
        let list = Listed::open(&path, 0);
        list.ask(1, "", false);
        list.ready(1);
        list.find(2, "red", "pear");
        assert_eq!(list.ready(2).matching, 2);
        list.ask(3, "red", false);
        list.ready(3);
        list.find(4, "red", "Pear");
        assert_eq!(list.ready(4).matching, 2);
        list.find(5, "red", "red");
        assert_eq!(list.ready(5).matching, 3);

        let mut log = OpenOptions::new().append(true).open(&path).unwrap();
        log.write_all(b" pie\nred pear").unwrap();
        list.find(6, "red", "pear");
        list.stream.ask(WorkListAsk { reload: true, ..WorkListAsk::default() });
        list.ready(6);
        list.find(7, "red", "pear");
        assert_eq!(list.ready(7).matching, 3, "what was found before grows with the file");
    }

    /// The filter of a page beside the screen counts while the page is made.
    #[test]
    fn a_page_that_would_take_too_much_fails_alone() {
        let scratch = Scratch::new("too-much");
        let list = Listed::open(&thousand_lines(&scratch), MOST_INDEX_BYTES - 200);
        list.ask(1, "", false);
        list.ready(1);
        let before_bytes = list.index_bytes();
        list.ask(2, "1", true);
        let reason = |shown: ListShown| shown.failure.map(|WorkFailure { reason, .. }| reason);
        assert_eq!(reason(list.ready(2)).as_deref(), Some("too_large"));
        assert_eq!(list.index_bytes(), before_bytes);
        list.ask(3, "", true);
        assert_eq!(list.ready(3).matching, 1000);
    }

    #[test]
    fn a_list_shows_its_items_again_once_a_filter_that_took_too_much_is_cleared() {
        let scratch = Scratch::new("too-much-cleared");
        let list = Listed::open(&thousand_lines(&scratch), MOST_INDEX_BYTES - 200);
        list.ask(1, "1", false);
        assert!(list.ready(1).failure.is_some());
        list.ask(2, "", false);
        let shown = list.ready(2);
        assert_eq!((shown.failure, shown.matching), (None, 1000));
    }

    #[test]
    fn what_a_list_may_not_have_leaves_the_others_their_room() {
        let (lists, asker) = (Lists::default(), Arc::from("asker"));
        let [mut one, mut other] = [(); 2].map(|()| lists.share(&asker).unwrap());
        one.hold(MOST_INDEX_BYTES - 100).unwrap();
        other.hold(200).unwrap_err();
        one.hold(MOST_INDEX_BYTES).unwrap();
    }

    #[test]
    fn the_screen_has_its_turn_between_pages() {
        let scratch = Scratch::new("turns");
        let path = scratch.0.join("log");
        fs::write(&path, "one\ntwo\n").unwrap();
        let pages = 2..=5;
        let mut asks = vec![asking(1, "", false)];
        asks.extend(pages.clone().map(|page| asking(page, "", true)));
        let list = Listed::open_with(&path, 0, asks);
        let mut answers = std::iter::repeat_with(|| list.answer().0);
        let screen = answers.by_ref().find(|shown| shown.number == 1 && shown.ready);
        assert!(screen.is_some());
        assert!(answers.any(|shown| shown.number == *pages.end()), "the screen was the last");
    }
}
