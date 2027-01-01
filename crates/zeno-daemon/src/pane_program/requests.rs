//! What a pane's program asks for, done by this daemon.
//!
//! Nothing here waits. Each piece of work tells how it ended through a channel and wakes the
//! program's thread, which makes the answer.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::{self, Debug};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Weak};
use std::time::Duration;

use zeno_core::file_ref::FileRef;
use zeno_core::names::{Mint, Minter};
use zeno_lua::host::{Exec, FileCall, FileList, Guards, Intent, IoFailure, PluginIdentity, Spawn};
use zeno_lua::loader::Layer;
use zeno_lua::pane_code::Call;
use zeno_lua::prompt::{self, Asks, Prompt};
use zeno_pane_program::{Driver, Reply, Wants, Work};
use zeno_rows::{Asked, ListSource, State};
use zeno_verbs::{Ending, Reason};

use super::Mail;
use crate::clock;
use crate::pane_view::ViewHandle;
use crate::programs::Reported;
use crate::session::Shared;
use crate::verbs::{self, Heard};
use crate::work::{self, Program};

/// How many pieces of work of each kind are done at once for one pane. Others wait their turn.
const MOST_EXECS: usize = 8;
const MOST_FILE_CALLS: usize = 8;
const MOST_COPIES: usize = 4;
const MOST_VERBS: usize = 32;
const MOST_QUESTIONS: usize = prompt::MOST_WAITING;
/// How many commands and lists may be open. One more is refused, since these may never end.
const MOST_SPAWNS: usize = 32;
const MOST_LISTS: usize = 16;
/// No command or read begins while the program has this much of older answers to read.
const MOST_ANSWERS_BYTES: usize = 16 * 1024 * 1024;
/// How often a thread that waits for a call to end looks whether anybody still wants to know.
const LOOKS_EVERY: Duration = Duration::from_secs(1);

pub(super) struct Requests {
    shared: Weak<Shared>,
    pane: String,
    plugin: PluginIdentity,
    /// Once its run is over, nothing more is done for the program.
    view: ViewHandle,
    run: work::Run,
    words: Receiver<Word>,
    post: Post,
    /// The number given last. Work has numbers of its own, since the program may use one of its
    /// again while a late word is on its way.
    last: u64,
    /// What has not begun, by the program's numbers.
    waiting: VecDeque<(u64, Work)>,
    begun: BTreeMap<u64, Begun>,
    /// By the program's numbers.
    lists: BTreeMap<u64, List>,
    on_screen: bool,
}

impl Debug for Requests {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        to.debug_struct("Requests").field("pane", &self.pane).finish_non_exhaustive()
    }
}

struct Begun {
    /// The program's number for it.
    id: u64,
    work: Doing,
}

/// Dropping one ends the work as far as that can be done.
enum Doing {
    Exec {
        _ticket: work::Ticket,
    },
    Copy {
        _ticket: work::Ticket,
    },
    /// A call on a file, or a read of a list that is not for the screen.
    File {
        _ticket: zeno_rows::Ticket,
        /// The list that it reads, which the program can close before it ends.
        list: Option<u64>,
    },
    /// A read that [`Requests::look`] answers.
    ScreenRead,
    Verb {
        operation: String,
        /// The thread that hears how it ends goes on while this is there.
        _wanted: Arc<()>,
    },
    Question {
        prompt: u64,
    },
    Spawn {
        program: Program,
        has_more: bool,
    },
}

struct List {
    number: u64,
    source: Arc<dyn ListSource>,
    screen: Option<Screen>,
}

/// What the program shows of a list.
struct Screen {
    asked: Asked,
    /// The number of the read, until it has its answer.
    waits: Option<u64>,
    given: Option<Reply>,
}

impl List {
    /// What the source has for the program's screen, once that is what the program asked for.
    fn for_screen(&self) -> Option<Reply> {
        let asked = &self.screen.as_ref()?.asked;
        let shown = self.source.shown();
        match &shown.state {
            State::NotConnected(machine) => {
                Some(Reply::failed("unreachable", format!("{machine} is not connected")))
            }
            _ if shown.asked != *asked => None,
            State::Loading => None,
            State::Ready => Some(Reply::of_page(Ok(shown.page.clone()))),
            State::Failed(why) => Some(Reply::of_page(Err(why.clone()))),
        }
    }
}

/// Tells the program's thread something from any other.
#[derive(Clone)]
struct Post {
    words: Sender<Word>,
    mail: Arc<Mail>,
}

impl Post {
    fn say(&self, word: Word) {
        if self.words.send(word).is_ok() {
            self.mail.wake();
        }
    }
}

enum Word {
    Ended {
        number: u64,
        reply: Box<dyn FnOnce() -> Reply + Send>,
    },
    /// A command has output, or has ended.
    Spoke {
        number: u64,
    },
    ListChanged {
        number: u64,
    },
}

impl Requests {
    pub(super) fn new(
        shared: Weak<Shared>,
        pane: String,
        plugin: PluginIdentity,
        view: ViewHandle,
        mail: Arc<Mail>,
        on_screen: bool,
    ) -> Requests {
        static RUNS: AtomicU64 = AtomicU64::new(1);
        let run = work::Run {
            plugin: plugin.clone(),
            owner: pane.clone(),
            number: RUNS.fetch_add(1, Ordering::Relaxed),
        };
        let (words, hears) = mpsc::channel();
        Requests {
            shared,
            pane,
            plugin,
            view,
            run,
            words: hears,
            post: Post { words, mail },
            last: 0,
            waiting: VecDeque::new(),
            begun: BTreeMap::new(),
            lists: BTreeMap::new(),
            on_screen,
        }
    }

    /// Does what the last line from the program wants, or has it wait its turn.
    pub(super) fn take(&mut self, driver: &mut Driver, wants: Wants) {
        // It may have written this before it could hear that it is to end.
        if !self.view.is_current() {
            return;
        }
        match wants {
            Wants::Nothing => {}
            Wants::Close => self.close_pane(),
            Wants::Cancel { id } => self.cancel(driver, id),
            // The next line can name the list already.
            Wants::Work { id, work: work @ Work::OpenList { .. } } => self.begin(driver, id, work),
            Wants::Work { id, work } => self.waiting.push_back((id, work)),
        }
    }

    pub(super) fn on_screen(&mut self, on_screen: bool) {
        self.on_screen = on_screen;
        for list in self.lists.values() {
            list.source.on_screen(on_screen);
        }
    }

    /// Gives the program what has come of its requests, and begins those that have room now.
    pub(super) fn go_on(&mut self, driver: &mut Driver) {
        while let Ok(word) = self.words.try_recv() {
            self.hear(driver, word);
        }
        self.take_output(driver);
        if self.waiting.is_empty() {
            return;
        }
        let is_read = driver.answers_bytes() < MOST_ANSWERS_BYTES;
        for (id, work) in std::mem::take(&mut self.waiting) {
            if self.has_room(&work, is_read) {
                self.begin(driver, id, work);
            } else {
                self.waiting.push_back((id, work));
            }
        }
    }

    fn hear(&mut self, driver: &mut Driver, word: Word) {
        match word {
            Word::Ended { number, reply } => {
                if let Some(Begun { id, .. }) = self.begun.remove(&number) {
                    driver.answer(id, reply());
                }
            }
            Word::Spoke { number } => {
                if let Some(Begun { work: Doing::Spawn { has_more, .. }, .. }) =
                    self.begun.get_mut(&number)
                {
                    *has_more = true;
                }
            }
            Word::ListChanged { number } => {
                let changed = self.lists.iter().find(|(_, list)| list.number == number);
                if let Some(id) = changed.map(|(id, _)| *id) {
                    self.look(driver, id);
                }
            }
        }
    }

    /// Answers the read for the program's screen, or says that what it gave is not so any more.
    fn look(&mut self, driver: &mut Driver, id: u64) {
        let Some(list) = self.lists.get_mut(&id) else { return };
        let Some(now) = list.for_screen() else { return };
        let Some(screen) = &mut list.screen else { return };
        if let Some(read) = screen.waits.take() {
            screen.given = Some(now.clone());
            if let Some(Begun { id, .. }) = self.begun.remove(&read) {
                driver.answer(id, now);
            }
        } else if screen.given.as_ref() != Some(&now) {
            driver.list_changed(id);
        }
    }

    /// Takes output only once the program has read what was taken before, so that a command waits
    /// for a program that is slower.
    fn take_output(&mut self, driver: &mut Driver) {
        self.begun.retain(|_, Begun { id, work }| {
            let Doing::Spawn { program, has_more } = work else { return true };
            if !*has_more || driver.has_lines(*id) {
                return true;
            }
            *has_more = false;
            let Reported { batches, exit, .. } = program.take();
            for batch in batches {
                driver.lines(*id, batch);
            }
            let is_over = exit.is_some();
            if let Some(exit) = exit {
                driver.answer(*id, Reply::of_exit(exit));
            }
            !is_over
        });
    }

    /// Whether `work` may begin. `is_read` is false while the program is behind on its answers.
    fn has_room(&self, work: &Work, is_read: bool) -> bool {
        let count =
            |is: fn(&Doing) -> bool| self.begun.values().filter(|begun| is(&begun.work)).count();
        match work {
            Work::Exec(_) => {
                count(|work| matches!(work, Doing::Exec { .. })) < MOST_EXECS && is_read
            }
            Work::File(_) | Work::ReadList { .. } => {
                count(|work| matches!(work, Doing::File { .. })) < MOST_FILE_CALLS && is_read
            }
            Work::Copy { .. } => count(|work| matches!(work, Doing::Copy { .. })) < MOST_COPIES,
            Work::OpenPane(_) | Work::Call { latest: false, .. } => {
                count(|work| matches!(work, Doing::Verb { .. })) < MOST_VERBS
            }
            Work::Ask(_) => count(|work| matches!(work, Doing::Question { .. })) < MOST_QUESTIONS,
            Work::Call { latest: true, .. } | Work::Spawn(_) | Work::OpenList { .. } => true,
        }
    }

    fn begin(&mut self, driver: &mut Driver, id: u64, work: Work) {
        self.last += 1;
        let number = self.last;
        let reads = if let Work::ReadList { list, .. } = &work { Some(*list) } else { None };
        match self.try_begin(id, number, work) {
            Ok(Some(work)) => {
                self.begun.insert(number, Begun { id, work });
                // The source may have it already.
                if let Some(list) = reads {
                    self.look(driver, list);
                }
            }
            Ok(None) => driver.list_opened(id),
            Err(reply) => driver.answer(id, reply),
        }
    }

    /// Begins work. None when that opened a list, and Err when it ended the work.
    fn try_begin(&mut self, id: u64, number: u64, work: Work) -> Result<Option<Doing>, Reply> {
        let gone = || Reply::of_failure(IoFailure::new("cancelled"));
        let shared = self.shared.upgrade().filter(|_| self.view.is_current()).ok_or_else(gone)?;
        Ok(Some(match work {
            Work::Exec(exec) => self.exec(&shared, number, *exec),
            Work::File(call) => self.file(&shared, number, call),
            Work::Copy { files, directory } => {
                let copied = self.ends(number, Reply::of_copy);
                Doing::Copy { _ticket: shared.work.copy(&self.run, files, directory, copied) }
            }
            Work::ReadList { list, asked, is_for_screen, reloads } => {
                self.read_list(number, list, asked, is_for_screen, reloads)?
            }
            Work::Spawn(spawn) => self.spawn(&shared, number, &spawn)?,
            Work::Ask(asks) => self.ask(&shared, number, asks).ok_or_else(gone)?,
            Work::OpenPane(intent) => self.verb(&shared, number, *intent)?,
            Work::Call { pane, call, latest: true } => {
                return Err(latest(&shared, &pane, call, &|| self.view.is_current()));
            }
            Work::Call { pane, call, latest: false } => {
                let Call { method, args, caller, through } = call;
                let guards = Guards::default();
                let intent = Intent::Call { pane, method, args, caller, through, guards };
                self.verb(&shared, number, intent)?
            }
            Work::OpenList { file, of } => {
                let list = self.open_list(&shared, number, &file, of)?;
                self.lists.insert(id, list);
                return Ok(None);
            }
        }))
    }

    /// Something to tell how work ended. The program's thread makes the reply of it.
    fn ends<T: Send + 'static>(
        &self,
        number: u64,
        reply: impl FnOnce(T) -> Reply + Send + 'static,
    ) -> Box<dyn FnOnce(T) + Send> {
        let post = self.post.clone();
        Box::new(move |ended| {
            post.say(Word::Ended { number, reply: Box::new(move || reply(ended)) });
        })
    }

    fn exec(&self, shared: &Shared, number: u64, exec: Exec) -> Doing {
        let directory = exec.directory.clone().unwrap_or_default();
        let ended = self.ends(number, Reply::of_exec);
        Doing::Exec { _ticket: shared.work.exec(&self.run, &directory, exec, ended) }
    }

    fn file(&self, shared: &Shared, number: u64, call: FileCall) -> Doing {
        let ticket = shared.work.file_call(&self.run, call, self.ends(number, Reply::of_file));
        Doing::File { _ticket: Box::new(ticket), list: None }
    }

    fn read_list(
        &mut self,
        number: u64,
        id: u64,
        asked: Asked,
        is_for_screen: bool,
        reloads: bool,
    ) -> Result<Doing, Reply> {
        let beside = |requests: &Requests, number, list: &List, asked| Doing::File {
            _ticket: list.source.page(asked, requests.ends(number, Reply::of_page)),
            list: Some(id),
        };
        // The program may have closed it while this waited.
        let mut list = self
            .lists
            .remove(&id)
            .ok_or_else(|| Reply::failed("invalid", format!("`list`: no list {id} is open")))?;
        if reloads {
            list.source.reload();
        }
        let doing = if is_for_screen {
            list.source.ask(asked.clone());
            let screen = Screen { asked, waits: Some(number), given: None };
            // A source answers only what its screen asked last.
            if let Some(Screen { asked, waits: Some(older), .. }) = list.screen.replace(screen) {
                let work = beside(self, older, &list, asked);
                if let Some(begun) = self.begun.get_mut(&older) {
                    begun.work = work;
                }
            }
            Doing::ScreenRead
        } else {
            beside(self, number, &list, asked)
        };
        self.lists.insert(id, list);
        Ok(doing)
    }

    fn spawn(&self, shared: &Shared, number: u64, spawn: &Spawn) -> Result<Doing, Reply> {
        let open = self.begun.values().filter(|begun| matches!(begun.work, Doing::Spawn { .. }));
        if open.count() >= MOST_SPAWNS {
            let error = format!("{MOST_SPAWNS} commands that `spawn` started have not ended");
            return Err(Reply::failed("too_many", error));
        }
        let post = self.post.clone();
        let wake = Box::new(move || post.say(Word::Spoke { number }));
        let directory = spawn.directory.clone().unwrap_or_default();
        let program = shared.work.spawn(&self.run, &directory, spawn, wake);
        let program = program.map_err(Reply::of_failure)?;
        Ok(Doing::Spawn { program, has_more: false })
    }

    fn open_list(
        &self,
        shared: &Shared,
        number: u64,
        file: &FileRef,
        of: FileList,
    ) -> Result<List, Reply> {
        if self.lists.len() >= MOST_LISTS {
            return Err(Reply::failed("too_many", format!("{MOST_LISTS} lists are open")));
        }
        let post = self.post.clone();
        let wake = Box::new(move || post.say(Word::ListChanged { number }));
        let source = shared.work.open_list(&self.run, file, of, wake);
        let source = source.map_err(Reply::of_failure)?;
        source.on_screen(self.on_screen);
        Ok(List { number, source, screen: None })
    }

    /// Asks the person, or nobody when the run is over.
    fn ask(&self, shared: &Shared, number: u64, asks: Asks) -> Option<Doing> {
        let id = prompt::next_id(clock::now_ms());
        let is_ours = self.plugin.source == Layer::Builtin.as_str();
        let prompt = Prompt {
            id,
            plugin: self.plugin.name.clone(),
            layer: if is_ours { Layer::Builtin } else { Layer::Local },
            asks: asks.clone(),
        };
        let answered = self.ends(number, move |answer| Reply::of_person(&asks, answer));
        let is_current = || self.view.is_current();
        let is_asked = shared.lock().ask_in_pane(&self.pane, prompt, answered, is_current);
        is_asked.then_some(Doing::Question { prompt: id })
    }

    /// Submits a verb, in the order of the requests, and has a thread hear how it ends.
    fn verb(&self, shared: &Shared, number: u64, mut intent: Intent) -> Result<Doing, Reply> {
        if let Intent::New { pane, .. } = &mut intent {
            // Drawn here, so that the newest call to the pane can wait for it to open.
            *pane = Some(Minter::new(Mint::Drawn).pane().to_string());
        }
        let operation = verbs::fresh_operation();
        let verbs = shared.plugins.verbs();
        let calling = verbs.call_for_program(self.plugin.name.as_str(), &operation, intent);
        if let Some(ending) = calling.called.ending {
            return Err(Reply::of_ending(ending));
        }
        let unheard = || Ending::unknown(Reason::NoAnswer);
        let Some(hearing) = calling.hearing else { return Err(Reply::of_ending(unheard())) };
        let ended = self.ends(number, Reply::of_ending);
        let wanted = Arc::new(());
        let is_wanted = Arc::downgrade(&wanted);
        let hears = move || {
            let ending = loop {
                match hearing.recv_timeout(LOOKS_EVERY) {
                    Ok(Heard::Ended(ending)) => break ending,
                    Ok(_) => {}
                    // The other pane may not end a method that it was asked to.
                    Err(RecvTimeoutError::Timeout) if is_wanted.strong_count() > 0 => {}
                    Err(_) => break unheard(),
                }
            };
            ended(ending);
        };
        let thread = std::thread::Builder::new().name("pane-program-verb".into()).spawn(hears);
        thread.map_err(|_| Reply::of_ending(unheard()))?;
        Ok(Doing::Verb { operation, _wanted: wanted })
    }

    fn close_pane(&self) {
        // The program hears of it as `close`.
        if let Some(shared) = self.shared.upgrade() {
            shared.lock().close_for_type(&self.pane, || self.view.is_current());
        }
    }

    /// Ends a request that has its answer already, or closes the list that it opened.
    fn cancel(&mut self, driver: &mut Driver, id: u64) {
        let cancelled = || Reply::of_failure(IoFailure::new("cancelled"));
        // The source of a closed list may end what it still reads as failed, or never.
        let screen = self.lists.remove(&id).and_then(|list| list.screen?.waits);
        let reads = self.begun.extract_if(.., |number, begun| {
            let reads_it = matches!(begun.work, Doing::File { list: Some(list), .. } if list == id);
            reads_it || Some(*number) == screen
        });
        for (_, read) in reads {
            driver.answer(read.id, cancelled());
        }
        // The program may open another list under this number.
        self.waiting.retain(|(waiting, work)| {
            let reads_it = matches!(work, Work::ReadList { list, .. } if *list == id);
            if reads_it {
                driver.answer(*waiting, cancelled());
            }
            !reads_it && *waiting != id
        });
        let gone: Vec<Begun> =
            self.begun.extract_if(.., |_, begun| begun.id == id).map(|(_, begun)| begun).collect();
        self.take_back(&gone);
    }

    /// Takes back the questions among these from the person, and the calls from other panes.
    fn take_back(&self, gone: &[Begun]) {
        let Some(shared) = self.shared.upgrade() else { return };
        for begun in gone {
            match &begun.work {
                Doing::Question { prompt } => shared.lock().withdraw_question(*prompt),
                Doing::Verb { operation, .. } => {
                    let verbs = shared.plugins.verbs();
                    verbs.cancel_for_program(self.plugin.name.as_str(), operation);
                }
                _ => {}
            }
        }
    }

    /// Ends all of it, and nothing more is heard.
    pub(super) fn end(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            shared.work.end_run(&self.run);
        }
        self.waiting.clear();
        self.lists.clear();
        let gone: Vec<Begun> = std::mem::take(&mut self.begun).into_values().collect();
        self.take_back(&gone);
    }
}

impl Drop for Requests {
    fn drop(&mut self) {
        self.end();
    }
}

fn latest(shared: &Shared, pane: &str, call: Call, is_current: &dyn Fn() -> bool) -> Reply {
    match verbs::calling::latest(shared, pane, call, is_current) {
        Ok(()) => Reply::of_ending(Ending::done()),
        Err(reason) => Reply::of_ending(Ending::refused(reason)),
    }
}
