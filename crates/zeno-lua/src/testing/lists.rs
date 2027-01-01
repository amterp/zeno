//! Lists of the files that a test keeps in memory.
//!
//! A directory of this machine, and a file here whose lines are followed, are read again when a test
//! changes a file. Any other list is read again when it is told to, or when its machine is back.
//! The same lists keep up in a daemon.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use zeno_core::diagnostics::poison;
use zeno_core::file_ref::{FileKind, FileRef};
use zeno_rows::{
    Asked, EntryName, Item, Key, ListSource, Page, Paged, Search, Shown, State, Ticket, line_text,
};

use super::host::RecordingHost;
use crate::host::{FileList, IoFailure, Wake};

/// The lists that are open, which a change of the files is told to.
#[derive(Clone, Debug, Default)]
pub(super) struct Lists {
    open: Arc<Mutex<Vec<Weak<FixtureList>>>>,
    hold_answers: Arc<AtomicBool>,
}

impl Lists {
    pub(super) fn open(
        &self,
        host: &RecordingHost,
        file: &FileRef,
        of: FileList,
        wake: Wake,
    ) -> Arc<dyn ListSource> {
        let list = Arc::new(FixtureList {
            host: host.clone(),
            file: file.clone(),
            of,
            wake,
            holds_answers: Arc::clone(&self.hold_answers),
            held: Mutex::new(Held::default()),
        });
        list.read();
        poison::lock(&self.open, "plugin.test.lists").push(Arc::downgrade(&list));
        list
    }

    fn all(&self) -> Vec<Arc<FixtureList>> {
        let mut lists = poison::lock(&self.open, "plugin.test.lists");
        lists.retain(|list| list.strong_count() > 0);
        lists.iter().filter_map(Weak::upgrade).collect()
    }

    /// Keeps the answers to what is asked from now on, or gives those that were kept.
    pub(super) fn hold_answers(&self, holds: bool) {
        self.hold_answers.store(holds, Ordering::SeqCst);
        for list in self.all().into_iter().filter(|_| !holds) {
            let mut held = list.held();
            let is_new = held.answered != held.asked;
            held.answered = held.asked.clone();
            drop(held);
            if is_new {
                (list.wake)();
            }
        }
    }

    /// Has each list of this machine's files look at them again.
    pub(super) fn files_changed(&self) {
        for list in self.all() {
            let follows = list.of != FileList::Lines { follow: false };
            if follows && list.host.has_here(&list.file) {
                list.read();
                (list.wake)();
            }
        }
    }

    pub(super) fn machine_changed(&self, daemon: &str) {
        for list in self.all().into_iter().filter(|list| list.file.daemon == daemon) {
            list.read();
            (list.wake)();
        }
    }
}

struct FixtureList {
    host: RecordingHost,
    file: FileRef,
    of: FileList,
    wake: Wake,
    holds_answers: Arc<AtomicBool>,
    held: Mutex<Held>,
}

impl std::fmt::Debug for FixtureList {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("FixtureList").field("file", &self.file).finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct Held {
    items: Vec<Item>,
    /// The items when they could last be read.
    known: Vec<Item>,
    state: State,
    asked: Asked,
    /// What the answer there is now is to.
    answered: Asked,
    generation: u64,
}

impl Default for Held {
    fn default() -> Held {
        let [items, known] = [Vec::new(), Vec::new()];
        let [asked, answered] = [Asked::default(), Asked::default()];
        Held { items, known, state: State::Loading, asked, answered, generation: 0 }
    }
}

impl FixtureList {
    fn held(&self) -> MutexGuard<'_, Held> {
        poison::lock(&self.held, "plugin.test.list")
    }

    fn read(&self) {
        let found = self.find();
        let mut held = self.held();
        let (items, state) = match found {
            Err(IoFailure { reason: "unreachable", .. }) => {
                (held.items.clone(), State::NotConnected(self.machine().to_string()))
            }
            Err(why) => (Vec::new(), State::Failed(why.worded().error.unwrap_or_default())),
            Ok(items) => (items, State::Ready),
        };
        if state == State::Ready {
            held.generation += u64::from(!has_lines_of(&items, &held.known));
            held.known.clone_from(&items);
        }
        (held.items, held.state) = (items, state);
    }

    fn machine(&self) -> &str {
        let FileRef { daemon, machine, .. } = &self.file;
        if machine.is_empty() { daemon } else { machine }
    }

    fn find(&self) -> Result<Vec<Item>, IoFailure> {
        match self.of {
            FileList::Entries => {
                let mut entries = self.host.entries_of(&self.file)?;
                entries.sort_by_cached_key(name_of);
                Ok(entries)
            }
            FileList::Lines { .. } => {
                let content = self.host.content_of(&self.file)?;
                let lines = content.split_inclusive(|byte| *byte == b'\n').zip(1..);
                let item = |(line, number): (&[u8], i64)| {
                    let line = line.strip_suffix(b"\n").unwrap_or(line);
                    Item::Line { number, text: line_text(line, false), cut: false }
                };
                Ok(lines.map(item).collect())
            }
        }
    }
}

fn page_of(items: &[Item], asked: &Asked) -> Result<Page, String> {
    let found = if asked.filter.is_empty() {
        None
    } else {
        let texts = [&asked.filter, &asked.find].into_iter().filter(|text| !text.is_empty());
        let searches = texts.map(|text| Search::new(text)).collect::<Result<Vec<_>, _>>()?;
        let holds = |item: &Item| match item {
            Item::Entry { name: text, .. } | Item::Line { text, .. } => {
                searches.iter().all(|search| search.is_in(text.as_bytes()))
            }
            Item::Given { .. } | Item::Made(_) => false,
        };
        let found = items.iter().enumerate().filter(|(_, item)| holds(item));
        Some(found.map(|(position, _)| position).collect::<Vec<_>>())
    };
    let place = |key: &Key| place(items, key);
    let item = |position: usize| items[position].clone();
    Ok(Page::of(items.len(), found.as_deref(), asked, place, item))
}

/// Where the item of a key is, or would be, and whether it is there.
fn place(items: &[Item], key: &Key) -> Option<(usize, bool)> {
    if let Some(at) = items.iter().position(|item| item.key() == *key) {
        return Some((at, true));
    }
    match key {
        Key::File(file) => {
            let name = file.path.rsplit('/').next().unwrap_or_default();
            let would_be = EntryName::new(name, file.kind == Some(FileKind::Directory));
            Some((items.partition_point(|item| name_of(item) < would_be), false))
        }
        Key::Number(line) => {
            let line = usize::try_from(line.saturating_sub(1)).unwrap_or(0);
            Some((line.min(items.len()), false))
        }
        Key::Text(_) => None,
    }
}

/// Whether the lines there `were` are still among these, the last of them perhaps grown.
fn has_lines_of(items: &[Item], were: &[Item]) -> bool {
    were.iter().enumerate().all(|(at, was)| match (was, items.get(at)) {
        (Item::Line { text: was, .. }, Some(Item::Line { text, .. })) => {
            was == text || (at + 1 == were.len() && text.starts_with(was.as_str()))
        }
        (Item::Line { .. }, _) => false,
        _ => true,
    })
}

fn name_of(item: &Item) -> EntryName {
    match item {
        Item::Entry { file, name, .. } => {
            EntryName::new(name, file.kind == Some(FileKind::Directory))
        }
        _ => EntryName::new("", false),
    }
}

/// Every answer is ready at once, so asking wakes nobody.
impl ListSource for FixtureList {
    fn ask(&self, asked: Asked) {
        let mut held = self.held();
        if !self.holds_answers.load(Ordering::SeqCst) {
            held.answered = asked.clone();
        }
        held.asked = asked;
    }

    fn asked(&self) -> Option<Asked> {
        Some(self.held().asked.clone())
    }

    fn shown(&self) -> Arc<Shown> {
        let held = self.held();
        let (state, page) = match page_of(&held.items, &held.answered) {
            Ok(page) => (held.state.clone(), page),
            Err(why) => (State::Failed(why), Page::default()),
        };
        Arc::new(Shown { asked: held.answered.clone(), state, page, generation: held.generation })
    }

    fn reload(&self) {
        // Whoever asks may hold a lock that the wake takes, and shows the list again anyway.
        self.read();
    }

    fn page(&self, asked: Asked, done: Paged) -> Ticket {
        if self.of != (FileList::Lines { follow: false }) {
            self.read();
        }
        let page = {
            let held = self.held();
            match &held.state {
                State::Failed(why) => Err(why.clone()),
                State::NotConnected(machine) => Err(format!("{machine} is not connected.")),
                State::Loading | State::Ready => page_of(&held.items, &asked),
            }
        };
        done(page);
        Box::new(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::channel;

    use zeno_rows::From;

    use super::*;
    use crate::crew::StateId;
    use crate::host::{FilesCopied, Host, PluginIdentity};

    struct Opened {
        list: Arc<dyn ListSource>,
        wakes: Arc<AtomicUsize>,
    }

    fn file(daemon: &str, path: &str) -> FileRef {
        FileRef { daemon: daemon.to_string(), path: path.to_string(), ..FileRef::default() }
    }

    fn open(host: &RecordingHost, file: &FileRef, of: FileList) -> Opened {
        let wakes = Arc::new(AtomicUsize::new(0));
        let woken = Arc::clone(&wakes);
        let wake = Box::new(move || {
            woken.fetch_add(1, Ordering::Relaxed);
        });
        let list = host
            .open_list(&PluginIdentity::for_test(), StateId::for_test(1), file, of, wake)
            .unwrap();
        list.ask(asked("", From::Index(0)));
        Opened { list, wakes }
    }

    fn asked(filter: &str, from: From) -> Asked {
        Asked { filter: filter.to_string(), from, count: 3, ..Asked::default() }
    }

    impl Opened {
        fn texts(&self) -> Vec<String> {
            let page = &self.list.shown().page;
            page.items.iter().map(text_of).collect()
        }

        /// How many items there are for a page beside the screen.
        fn total_beside(&self) -> usize {
            let (pages, page) = channel();
            let done = Box::new(move |page| pages.send(page).unwrap());
            let _ticket = self.list.page(asked("", From::Index(0)), done);
            page.recv().unwrap().unwrap().total
        }

        fn wakes(&self) -> usize {
            self.wakes.load(Ordering::Relaxed)
        }
    }

    fn text_of(item: &Item) -> String {
        match item {
            Item::Entry { name: text, .. } | Item::Line { text, .. } => text.clone(),
            Item::Given { .. } | Item::Made(_) => panic!("a list of files has {item:?}"),
        }
    }

    fn put(host: &RecordingHost, file: &FileRef, content: &str) {
        host.fixture_file(&host.fixture_path(file), Some(content.as_bytes())).unwrap();
    }

    #[test]
    fn a_directory_has_its_directories_first_and_follows_its_files() {
        let host = RecordingHost::new();
        for path in ["/work/b.txt", "/work/A.txt", "/work/src/main.rs", "/other/c.txt"] {
            put(&host, &file("", path), "text");
        }
        let work = open(&host, &file("", "/work"), FileList::Entries);
        assert_eq!(work.list.shown().state, State::Ready);
        assert_eq!(work.texts(), ["src", "A.txt", "b.txt"]);
        let page = work.list.shown().page.clone();
        let Item::Entry { file: src, .. } = &page.items[0] else { panic!("{page:?}") };
        assert_eq!((src.path.as_str(), src.kind), ("/work/src", Some(FileKind::Directory)));
        let Item::Entry { file: text, .. } = &page.items[1] else { panic!("{page:?}") };
        assert_eq!((text.kind, text.size_bytes), (Some(FileKind::File), Some(4)));

        let before = work.wakes();
        host.fixture_file("/work/A.txt", None).unwrap();
        assert_eq!((work.texts(), work.wakes()), (vec!["src".into(), "b.txt".into()], before + 1));
        let gone = file("", "/work/A.txt");
        work.list.ask(asked("", From::Around(Key::File(gone))));
        let at = work.list.shown().page.at.expect("where it would be");
        assert_eq!((at.index, at.exact), (1, false));

        work.list.ask(asked("B.T", From::Index(0)));
        let page = work.list.shown().page.clone();
        assert_eq!((work.texts(), page.matching, page.total), (vec!["b.txt".into()], 1, 2));
    }

    #[test]
    fn what_cannot_be_listed_says_why() {
        let host = RecordingHost::new();
        put(&host, &file("", "/work/a.txt"), "text");
        let failed = |path, of| match open(&host, &file("", path), of).list.shown().state.clone() {
            State::Failed(why) => why,
            other => panic!("{path}: {other:?}"),
        };
        assert_eq!(failed("/none", FileList::Entries), "No such file or directory.");
        assert_eq!(failed("/work/a.txt", FileList::Entries), "Not a directory");
        assert_eq!(
            failed("/none", FileList::Lines { follow: false }),
            "No such file or directory."
        );
        assert_eq!(failed("/work", FileList::Lines { follow: false }), "It is not a regular file.");
    }

    #[test]
    fn the_lines_of_a_file_keep_their_numbers_while_it_grows() {
        let host = RecordingHost::new();
        let log = file("", "/a.log");
        put(&host, &log, "one\r\ntwo\nthr");
        let lines = open(&host, &log, FileList::Lines { follow: false });
        assert_eq!(lines.texts(), ["one", "two", "thr"]);
        let first = lines.list.shown().generation;

        put(&host, &log, "one\r\ntwo\nthree\nfour\n");
        assert_eq!(lines.texts(), ["one", "two", "thr"], "it was not asked to read again");
        lines.list.reload();
        lines.list.ask(asked("", From::End));
        assert_eq!(lines.texts(), ["two", "three", "four"]);
        assert_eq!(lines.list.shown().generation, first);

        put(&host, &log, "other\n");
        lines.list.reload();
        assert_eq!(lines.texts(), ["other"]);
        assert_ne!(lines.list.shown().generation, first);
    }

    #[test]
    fn the_lines_of_a_file_that_is_followed_grow_with_it() {
        let host = RecordingHost::new();
        let [here, there] = ["", "far"].map(|daemon| file(daemon, "/a.log"));
        let follow = FileList::Lines { follow: true };
        for log in [&here, &there] {
            put(&host, log, "one\n");
        }
        let [near, far] = [&here, &there].map(|log| open(&host, log, follow));
        for log in [&here, &there] {
            put(&host, log, "one\ntwo\n");
        }
        assert_eq!(near.texts(), ["one", "two"]);
        assert!(near.wakes() > 0);
        assert_eq!((far.texts(), far.wakes()), (vec!["one".into()], 0));
    }

    #[test]
    fn a_page_beside_the_screen_is_of_what_is_there_now() {
        let host = RecordingHost::new();
        let [here, there] = ["", "far"].map(|daemon| file(daemon, "/a.log"));
        for log in [&here, &there] {
            put(&host, log, "one\n");
        }
        let far = open(&host, &there, FileList::Lines { follow: true });
        let still = open(&host, &here, FileList::Lines { follow: false });
        for log in [&here, &there] {
            put(&host, log, "one\ntwo\n");
        }
        assert_eq!((far.total_beside(), still.total_beside()), (2, 1));
    }

    #[test]
    fn a_file_that_comes_back_with_other_lines_is_told_from_the_same_one() {
        let host = RecordingHost::new();
        let log = file("", "/a.log");
        put(&host, &log, "one\n");
        let lines = open(&host, &log, FileList::Lines { follow: true });
        let first = lines.list.shown().generation;
        for (content, is_same) in [("one\ntwo\n", true), ("other\n", false)] {
            host.fixture_file("/a.log", None).unwrap();
            assert!(matches!(lines.list.shown().state, State::Failed(_)));
            put(&host, &log, content);
            assert_eq!(lines.list.shown().generation == first, is_same, "{content}");
        }
    }

    #[test]
    fn a_directory_shows_an_empty_folder_that_was_copied_into_it() {
        let host = RecordingHost::new();
        for path in ["/from/folder/a.txt", "/once/b.txt", "/twice/c.txt"] {
            put(&host, &file("", path), "text");
        }
        let copy = |from: &str, into: &str| {
            let done = Box::new(|copied: FilesCopied| assert_eq!(copied.failure, None));
            host.copy_files(
                &PluginIdentity::for_test(),
                StateId::for_test(1),
                vec![file("", from)],
                file("", into),
                done,
            );
        };
        copy("/from/folder", "/once");
        // Only a folder that was copied is there without a file in it.
        host.fixture_file("/once/folder/a.txt", None).unwrap();
        let twice = open(&host, &file("", "/twice"), FileList::Entries);
        copy("/once/folder", "/twice");
        assert_eq!(twice.texts(), ["folder", "c.txt"]);
    }

    #[test]
    fn a_list_of_another_machine_waits_for_its_link() {
        let host = RecordingHost::new();
        let there = file("far", "/work");
        put(&host, &file("far", "/work/a.txt"), "text");
        let list = open(&host, &there, FileList::Entries);
        assert_eq!(list.texts(), ["a.txt"]);

        host.recorded().down.insert("far".to_string());
        host.lists.machine_changed("far");
        assert_eq!(list.list.shown().state, State::NotConnected("far".to_string()));
        assert_eq!(list.texts(), ["a.txt"], "it shows what there was");

        put(&host, &file("far", "/work/b.txt"), "text");
        host.recorded().down.clear();
        host.lists.machine_changed("far");
        assert_eq!((list.texts(), list.wakes()), (vec!["a.txt".into(), "b.txt".into()], 2));
        assert_eq!(list.list.shown().state, State::Ready);
    }
}
