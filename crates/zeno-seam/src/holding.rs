//! This process's side of the record of which window holds each tab.
//!
//! The rules are the core's (`zeno_core::composition::holding`); what is here is the part
//! that needs a process: which windows are this process's, the file the record is kept in, and
//! the clock.
//!
//! Every window of an install is a window of this one process, and no second process of the
//! install can run beside it (mip/0006-one-process.md, section 5; Fencil:
//! one-process-for-all-windows). So the record is this
//! process's alone: read once at startup, written whole whenever it changes, and kept for the
//! next launch to read. Nothing else writes it while this process runs, so nothing is locked and
//! nothing is read back.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zeno_core::composition::holding::{from_toml, to_toml, written_by_a_newer_zeno};
use zeno_core::composition::{DaemonId, HeldWindow, Holders, Taker, WindowName};
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::intent::Refusal;
use zeno_core::mirror::backend::TabId;
use zeno_daemon_proto::install;

/// How long an ask for a closed window holds back another. Far longer than the shell takes to open
/// a window, which then says it is open and is asked nothing more.
const STARTING: Duration = Duration::from_secs(10);

/// This process's windows, and what it last read about which window holds each tab.
#[derive(Debug)]
pub(crate) struct Holding {
    /// Where this process answers requests, or empty for one nothing outside can reach. Every
    /// window here answers on it.
    socket: String,
    /// The file the record is kept in, or `None` for a process with nowhere to write one - which
    /// is every test that names none. Its windows then share every tab among themselves, and a
    /// process with one window holds every tab, as a single window always did.
    record: Option<PathBuf>,
    /// The record, as this process has it: read at startup and changed here since.
    holders: Holders,
    /// Whether the record on disk was written by a newer Zeno, which this process then leaves
    /// alone: writing back what it could read of it would throw the rest away.
    newer_on_disk: bool,
    /// The machines this process follows, as it last wrote them into its windows' rows. Every
    /// window here follows the same ones.
    daemons: BTreeSet<DaemonId>,
    /// Closed windows this process has asked the shell to reopen.
    ///
    /// Remembered so that two requests close together - a double click on a notification - ask
    /// once. The second arrives before the shell has opened the window and said so.
    reopening: BTreeMap<WindowName, Reopening>,
    /// The windows this process shows, by name.
    here: BTreeMap<WindowName, Here>,
}

/// One of this process's windows, as the record needs it.
#[derive(Debug, Clone)]
struct Here {
    /// Where its arrangement is written, or empty for a window that remembers nothing.
    arrangement: String,
    /// Whether it has said it is open and not yet said it closed. While it is, a record that
    /// has lost its row is given it back.
    open: bool,
    /// Whether it has said it closed. Until it does it counts as open to everything asking
    /// whether a window is, as a window always has itself, including in the moment before it
    /// has said so.
    closed: bool,
}

/// An ask for a closed window that the shell has not answered yet.
#[derive(Debug, Clone)]
struct Reopening {
    asked: Instant,
    /// The count of moves by hand the asking request carried, if it carried one: the shell drops
    /// the ask once the count has moved on.
    since: Option<u64>,
    /// A later ask carrying no count, held back by this one: asked in its place if the shell
    /// drops this one.
    wanted: Option<Reask>,
}

/// What an ask that carries no count wants the reopened window to show, and whether the
/// workspace made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reask {
    pub(crate) show: String,
    pub(crate) by_workspace: bool,
}

/// Which of two asks carrying no count to keep: one naming a pane to show over one naming none,
/// whose open it also carries out, and otherwise the later.
fn preferred(earlier: Option<Reask>, later: Reask) -> Reask {
    match earlier {
        Some(earlier) if later.show.is_empty() && !earlier.show.is_empty() => earlier,
        _ => later,
    }
}

impl Default for Holding {
    fn default() -> Holding {
        let mut holding = Holding::new("", "");
        holding.register("");
        holding
    }
}

impl Holding {
    pub(crate) fn new(record: &str, socket: &str) -> Holding {
        let record = (!record.is_empty()).then(|| PathBuf::from(record));
        let newer_on_disk = record.as_deref().is_some_and(|record| {
            std::fs::read_to_string(record).is_ok_and(|text| written_by_a_newer_zeno(&text))
        });
        if newer_on_disk {
            log::warn(
                "holding.newer",
                fields! {
                    "record" => record.as_deref().map(Path::display).map(|path| path.to_string()).unwrap_or_default(),
                    "impact" => "a newer Zeno wrote the record of which window holds each tab, \
                                 so this one will not write over it: which window holds each tab \
                                 is kept only while this Zeno runs, and the next launch of this \
                                 version reopens no window from it",
                    "check" => "whether an older Zeno was launched after a newer one; running \
                                the newer one again reads the record as it was left",
                },
            );
        }
        Holding {
            socket: socket.to_string(),
            holders: record.as_deref().map(read).unwrap_or_default(),
            newer_on_disk,
            record,
            daemons: BTreeSet::new(),
            reopening: BTreeMap::new(),
            here: BTreeMap::new(),
        }
    }

    /// Takes on a window of this process, and answers what it is called: `window-2` for
    /// `.../windows/window-2.toml`.
    ///
    /// A window told to remember nothing has no arrangement to be named after, and is named
    /// after its process instead. It cannot be reopened, so it holds its tabs only while it is
    /// open - the core forgets a closed window with no arrangement.
    pub(crate) fn register(&mut self, arrangement: &str) -> WindowName {
        let name = Path::new(arrangement)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .filter(|stem| !stem.is_empty())
            .map_or_else(|| self.unnamed(), WindowName::new);
        self.here.insert(
            name.clone(),
            Here { arrangement: arrangement.to_string(), open: false, closed: false },
        );
        name
    }

    /// A name for a window with no arrangement, after its process: `pid-4321`, then
    /// `pid-4321-2` for a second one.
    fn unnamed(&self) -> WindowName {
        unnamed(self.here.keys().filter(|name| name.as_str().starts_with("pid-")).count())
    }

    /// This process's windows that are open: every one that has not said it closed. Every open
    /// window of the install is one of these.
    pub(crate) fn open_here(&self) -> BTreeSet<WindowName> {
        self.here.iter().filter(|(_, here)| !here.closed).map(|(name, _)| name.clone()).collect()
    }

    fn is_open_here(&self, window: &WindowName) -> bool {
        self.here.get(window).is_some_and(|here| !here.closed)
    }

    /// This process's windows that have said they are open, which are the rows it writes.
    fn said_open(&self) -> BTreeSet<WindowName> {
        self.here.iter().filter(|(_, here)| here.open).map(|(name, _)| name.clone()).collect()
    }

    /// Whether this process keeps the record in a file. One that does not lets its windows
    /// share every tab, which is not a state the record describes.
    pub(crate) fn keeps_record(&self) -> bool {
        self.record.is_some()
    }

    pub(crate) fn holders(&self) -> &Holders {
        &self.holders
    }

    /// Whether a window holds a tab, as the record last said.
    pub(crate) fn holds(&self, window: &WindowName, tab: &TabId) -> bool {
        self.holders.holder(tab) == Some(window)
    }

    /// The window holding a tab other than `me`, if one does.
    pub(crate) fn elsewhere(&self, me: &WindowName, tab: &TabId) -> Option<&HeldWindow> {
        let holder = self.holders.holder(tab).filter(|holder| *holder != me)?;
        self.holders.window(holder)
    }

    /// Says a window is open, and settles what the record says about windows that are not.
    ///
    /// `answered` and `described` are what the machines this process follows hold, which is how
    /// rows for tabs long gone stop accumulating (`Holders::prune`). Once per launch is enough
    /// for that, and it is the one moment every window reliably passes through.
    pub(crate) fn open(
        &mut self,
        me: &WindowName,
        answered: &BTreeSet<DaemonId>,
        described: impl Fn(&TabId) -> bool,
    ) {
        if !self.here.contains_key(me) {
            return;
        }
        let window = self.row(me, now());
        let mine = self.here.clone();
        self.change(move |holders| {
            // Before registering this window, so the question is about the others. A window
            // whose arrangement is gone can never be reopened, and a tab it held would otherwise
            // be held by nobody who could ever show it.
            holders.forget(|window| {
                !mine.contains_key(&window.name)
                    && (window.arrangement.is_empty() || !Path::new(&window.arrangement).exists())
            });
            holders.opened(window);
            holders.prune(answered, described);
        });
        if let Some(here) = self.here.get_mut(me) {
            here.open = true;
            here.closed = false;
        }
        // It is open, so a request to reopen it has been answered: the next one, after it closes
        // again, is a new request rather than the same one repeated.
        self.reopening.remove(me);
    }

    /// A window's row in the record.
    fn row(&self, me: &WindowName, focused: i64) -> HeldWindow {
        HeldWindow {
            name: me.clone(),
            arrangement: self.here.get(me).map(|here| here.arrangement.clone()).unwrap_or_default(),
            socket: self.socket.clone(),
            pid: std::process::id(),
            install: install::INSTALL.to_string(),
            focused,
            daemons: self.daemons.clone(),
        }
    }

    /// Whether this process's rows already name exactly these machines.
    pub(crate) fn follows_exactly<'a>(&self, daemons: impl Iterator<Item = &'a DaemonId>) -> bool {
        self.daemons.iter().eq(daemons)
    }

    /// Says which machines this process follows, so that a tab on one it does not follow is left
    /// to a window that does. Written into the rows of the windows that are open; a window not
    /// open yet writes it with the rest of its row.
    pub(crate) fn follow(&mut self, daemons: BTreeSet<DaemonId>) {
        self.daemons = daemons;
        let open = self.said_open();
        if !open.is_empty() {
            let daemons = self.daemons.clone();
            self.change(|holders| {
                for me in &open {
                    holders.follows(me, daemons.clone());
                }
            });
        }
    }

    /// Whether a window has said it is open, and not since said it closed.
    pub(crate) fn has_opened(&self, me: &WindowName) -> bool {
        self.here.get(me).is_some_and(|here| here.open)
    }

    /// Says a window has closed. It keeps its tabs, so reopening it comes back to them.
    pub(crate) fn close(&mut self, me: &WindowName) {
        if let Some(here) = self.here.get_mut(me) {
            here.open = false;
            here.closed = true;
        }
        self.change(|holders| holders.closed(me));
    }

    /// The closed windows whose every tab is `gone`, which reopening would only bring back empty.
    ///
    /// One never opened here is left out: a program made it at the daemon, and may be about to
    /// give it its tabs. So is one the shell is opening.
    pub(crate) fn emptied(&self, gone: impl Fn(&HeldWindow, &TabId) -> bool) -> Vec<WindowName> {
        let open_here = self.open_here();
        let opening = |window: &HeldWindow| {
            self.reopening.get(&window.name).is_some_and(|asked| asked.asked.elapsed() < STARTING)
        };
        self.holders
            .windows()
            .filter(|window| {
                window.pid == 0
                    && window.focused != 0
                    && window.install == install::INSTALL
                    && !open_here.contains(&window.name)
                    && !opening(window)
            })
            .filter(|window| self.holders.held_by(&window.name).all(|tab| gone(window, tab)))
            .map(|window| window.name.clone())
            .collect()
    }

    /// Forgets closed windows, and which tabs they held.
    pub(crate) fn forget(&mut self, closed: &[WindowName]) {
        self.change(|holders| holders.forget(|window| closed.contains(&window.name)));
    }

    /// Says a window has come to the front, which makes it the one a tab nobody holds joins.
    pub(crate) fn focused(&mut self, me: &WindowName) {
        self.change(|holders| holders.focused(me, now()));
    }

    /// Says this process is asking for a closed window back, and whether it had not already.
    ///
    /// `since` is the count of moves by hand the asking request carried, and `moves` the count
    /// now. An ask whose count is no longer `moves` is one the shell will drop (`NotReopened`), so
    /// it holds back no later ask. An ask carrying no count that one carrying a count holds back
    /// is kept as `reask`, for [`Holding::not_reopening`] to ask in its place.
    ///
    /// Answers the ask to send, or `None` when it is held back. That is `reask` itself, unless an
    /// outdated ask it replaces held back one naming a pane to show and `reask` names none:
    /// opening onto that pane opens the window too.
    pub(crate) fn ask_to_reopen(
        &mut self,
        window: &WindowName,
        since: Option<u64>,
        moves: u64,
        reask: Reask,
    ) -> Option<Reask> {
        let now = Instant::now();
        let outdated = |held: &Reopening| held.since.is_some_and(|carried| carried != moves);
        // An outdated ask still waits for the shell's `NotReopened`, which asks for what it held
        // back.
        self.reopening.retain(|_, held| {
            now.duration_since(held.asked) < STARTING && (!outdated(held) || held.wanted.is_some())
        });
        let (wanted, reask) = match self.reopening.get_mut(window) {
            Some(held) if !outdated(held) => {
                if held.since.is_some() && since.is_none() {
                    held.wanted = Some(preferred(held.wanted.take(), reask));
                }
                return None;
            }
            // This ask takes the outdated one's place. One carrying a count keeps what that one
            // held back, for its own drop to ask for; one carrying none asks for the window
            // itself, onto the held-back ask's pane if it names none.
            Some(held) => match (since, held.wanted.take()) {
                (Some(_), wanted) => (wanted, reask),
                (None, wanted) => (None, preferred(wanted, reask)),
            },
            None => (None, reask),
        };
        self.reopening.insert(window.clone(), Reopening { asked: now, since, wanted });
        Some(reask)
    }

    /// Says the shell did not reopen a window it was asked for by a request carrying `since`, so
    /// the next request for it asks again rather than waiting for the first to go stale. An ask
    /// made since, with another count, is left alone. Answers the ask it held back, if one did
    /// and `still_wanted` accepts it, which is now asked for in its place.
    pub(crate) fn not_reopening(
        &mut self,
        window: &WindowName,
        since: u64,
        still_wanted: impl Fn(&Reask) -> bool,
    ) -> Option<Reask> {
        let held = self.reopening.get(window).filter(|held| held.since == Some(since))?.clone();
        if let Some(reask) = held.wanted.filter(|reask| still_wanted(reask)) {
            self.reopening.insert(
                window.clone(),
                Reopening { asked: Instant::now(), since: None, wanted: None },
            );
            Some(reask)
        } else {
            self.reopening.remove(window);
            None
        }
    }

    /// Enters a window no process of this install has shown in the record, closed, and answers
    /// where its arrangement goes: beside the other windows', under its own name.
    ///
    /// None, and nothing entered, when this process could never open it: its windows remember
    /// nothing, so there is no directory to keep an arrangement in, or the name is not one a
    /// file can take, or it is the name of some process's window that remembered nothing.
    pub(crate) fn adopt(&mut self, window: &WindowName) -> Option<PathBuf> {
        let name = window.as_str();
        if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\']) {
            return None;
        }
        if named_after_a_process(window) || self.is_open_here(window) {
            return None;
        }
        let beside = self
            .here
            .values()
            .map(|here| here.arrangement.as_str())
            .chain(self.holders.windows().map(|row| row.arrangement.as_str()))
            .find(|arrangement| !arrangement.is_empty())?;
        let arrangement = Path::new(beside).parent()?.join(format!("{name}.toml"));
        let row = HeldWindow {
            name: window.clone(),
            arrangement: arrangement.to_string_lossy().into_owned(),
            socket: String::new(),
            pid: 0,
            install: install::INSTALL.to_string(),
            focused: 0,
            daemons: self.daemons.clone(),
        };
        self.change(|holders| holders.opened(row));
        Some(arrangement)
    }

    /// Takes a tab a window is about to ask a daemon to make.
    ///
    /// Before the request rather than after its answer: the daemon announces the tab before it
    /// answers, and every window hears it, so a tab nobody held in that moment would go to
    /// whichever window came to the front last.
    pub(crate) fn making(&mut self, me: &WindowName, tab: &TabId) {
        self.change(|holders| holders.take(tab.clone(), me));
    }

    /// Takes the tabs among these that nobody holds for a window, in one write.
    ///
    /// What a window reopening does with the tabs its arrangement lists. One another window has
    /// taken since is left where it is.
    pub(crate) fn keep(&mut self, me: &WindowName, listed: &[TabId]) {
        if listed.iter().all(|tab| self.holders.holder(tab).is_some()) {
            return;
        }
        self.change(|holders| {
            for tab in listed {
                if holders.holder(tab).is_none() {
                    holders.take(tab.clone(), me);
                }
            }
        });
    }

    /// Gives a tab to a window, this one or another, open or closed.
    pub(crate) fn give(&mut self, tab: &TabId, window: &WindowName) {
        self.change(|holders| holders.take(tab.clone(), window));
    }

    /// The window a caller means: `me` for nothing, the window in front for this app's pid, or a
    /// window by name, open or closed.
    ///
    /// A pid names only an open window, because a closed window has no process - and a pid whose
    /// window has gone is a number the next process may already have. Every open window is this
    /// process's, so only this process's own pid names any of them, and it means the one in front
    /// (mip/0006-one-process.md, Compatibility): what a pid meant when each window was a process.
    pub(crate) fn destination(
        &self,
        me: &WindowName,
        front: &WindowName,
        said: &str,
    ) -> Result<WindowName, Refusal> {
        if said.is_empty() {
            return Ok(me.clone());
        }
        if let Ok(pid) = said.parse::<u32>() {
            if pid == std::process::id() {
                return Ok(front.clone());
            }
            return Err(Refusal::NotThere(format!(
                "no open window has pid {pid}, so nothing was moved. `zeno window list` shows \
                 the windows that are open, and a closed one is named rather than numbered: {}.",
                self.known()
            )));
        }
        let name = WindowName::new(said);
        // A window closed here and since forgotten is in `here` alone, and a tab given to it would
        // be one nobody could show.
        if self.is_open_here(&name) || self.holders.window(&name).is_some() {
            return Ok(name);
        }
        Err(Refusal::NotThere(format!(
            "no window is called {said}, so nothing was moved. The windows there are: {}.",
            self.known()
        )))
    }

    /// Every window the record knows, as a person would name each.
    fn known(&self) -> String {
        let open_here = self.open_here();
        self.holders
            .windows()
            .map(|window| {
                if open_here.contains(&window.name) {
                    window.name.to_string()
                } else {
                    format!("{} (closed)", window.name)
                }
            })
            .collect::<Vec<String>>()
            .join(", ")
    }

    /// Takes the tabs nobody holds on this machine, if one of this process's windows is the one
    /// they join, for that window.
    ///
    /// Answers with what was taken; the record says by which window.
    pub(crate) fn take_unheld(&mut self, daemon: &DaemonId, described: &[TabId]) -> Vec<TabId> {
        let unheld: Vec<TabId> =
            described.iter().filter(|tab| self.holders.holder(tab).is_none()).cloned().collect();
        if unheld.is_empty() {
            return Vec::new();
        }
        let open_here = self.open_here();
        let joins = match self.holders.taker(daemon, |window| open_here.contains(&window.name)) {
            Taker::Window(taker) if self.here.contains_key(&taker) => taker,
            // With nowhere to keep the record, one of this process's windows holds it whether or
            // not any has said it is open: the one in front, or failing that the first by name. A
            // single window holds every tab, as it always did.
            _ if self.record.is_none() => match self.here.keys().next() {
                Some(first) => first.clone(),
                None => return Vec::new(),
            },
            other => {
                log::debug(
                    "holding.passed_over",
                    fields! {
                        "daemon" => daemon.to_string(),
                        "tabs" => join(&unheld),
                        "taker" => match other {
                            Taker::Window(window) => window.to_string(),
                            Taker::Nobody => "nobody".to_string(),
                        },
                    },
                );
                return Vec::new();
            }
        };
        self.change(|holders| {
            for tab in &unheld {
                if holders.holder(tab).is_none() {
                    holders.take(tab.clone(), &joins);
                }
            }
        });
        let taken: Vec<TabId> = unheld.into_iter().filter(|tab| self.holds(&joins, tab)).collect();
        if !taken.is_empty() {
            log::info(
                "holding.taken",
                fields! {
                    "daemon" => daemon.to_string(),
                    "window" => joins.to_string(),
                    "tabs" => join(&taken),
                },
            );
        }
        taken
    }

    /// Changes the record, and writes it.
    fn change(&mut self, work: impl FnOnce(&mut Holders)) {
        work(&mut self.holders);
        if self.newer_on_disk {
            return;
        }
        if let Some(record) = &self.record {
            write(record, &self.holders);
        }
    }
}

/// What a window with no arrangement is called, the `nth` such window of this process counting
/// from zero.
fn unnamed(nth: usize) -> WindowName {
    match nth {
        0 => WindowName::new(format!("pid-{}", std::process::id())),
        nth => WindowName::new(format!("pid-{}-{}", std::process::id(), nth + 1)),
    }
}

/// Whether a window is called what [`unnamed`] calls one: a window that remembered nothing, which
/// is gone for good once its process is.
pub(crate) fn named_after_a_process(window: &WindowName) -> bool {
    window.as_str().starts_with("pid-")
}

/// The name of the first window of a process that has registered none, which is what a session
/// nobody has started yet calls its window.
pub(crate) fn first_unnamed() -> WindowName {
    unnamed(0)
}

/// The arrangements of this install's windows that were open when Zeno last ended, for the
/// launch to open again, focused longest ago first.
///
/// Read before any session exists, which is why it takes the record's path rather than a
/// `Holding`: the answer decides what the launch tells the core about its first window. A record
/// that cannot be read is nothing to reopen, and the launch opens one window as it always did.
pub(crate) fn reopening(record: &str) -> Vec<String> {
    if record.is_empty() {
        return Vec::new();
    }
    // Every row the last process of this install left open is a window open when it ended: this
    // launch holds the app, so no process of the install is still running to be showing one.
    read(Path::new(record))
        .open_when_last_ended(install::INSTALL, |arrangement| Path::new(arrangement).exists())
}

/// The record as the file holds it: empty when there is no file yet, and empty with a warning
/// when this build cannot read it.
fn read(record: &Path) -> Holders {
    match std::fs::read_to_string(record) {
        Ok(text) => from_toml(&text).unwrap_or_else(|detail| {
            unreadable(&detail);
            Holders::new()
        }),
        Err(_) => Holders::new(),
    }
}

/// Writes the record whole, through a file beside it renamed into place, so the next launch never
/// reads one half written.
fn write(record: &Path, holders: &Holders) {
    let staged = record.with_extension("writing");
    let written = record
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&staged, to_toml(holders)))
        .and_then(|()| std::fs::rename(&staged, record));
    if let Err(failure) = written {
        log::warn(
            "holding.save.failed",
            fields! {
                "record" => record.display(),
                "detail" => failure.to_string(),
                "impact" => "which window holds each tab is right while Zeno runs, but the next \
                             launch reads what was last written: it may reopen a window's tabs in \
                             another, or not reopen a window that was open",
                "check" => "whether the state directory is writable and the disk has room",
            },
        );
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_millis()).ok())
        .unwrap_or(0)
}

fn join(tabs: &[TabId]) -> String {
    tabs.iter().map(TabId::as_str).collect::<Vec<&str>>().join(",")
}

fn unreadable(detail: &str) {
    log::warn(
        "holding.unreadable",
        fields! {
            "detail" => detail,
            "impact" => "the record of which window holds each tab was read as empty, so no \
                         window reopens from it and every tab joins the window in front; it is \
                         written afresh at the next change",
            "check" => "whether a newer Zeno wrote it, and what is in the file; deleting it is \
                        safe, and costs only which closed window held which tab",
        },
    );
}

#[cfg(test)]
mod tests {
    use super::{Holding, Reask};
    use zeno_core::composition::WindowName;

    fn script(show: &str) -> Reask {
        Reask { show: show.to_string(), by_workspace: false }
    }

    fn workspace() -> Reask {
        Reask { show: String::new(), by_workspace: true }
    }

    /// An ask carrying no count, held back by one the shell then drops, is handed back to be
    /// asked in its place, even after an ask for another window has pruned what went stale.
    #[test]
    fn a_held_back_ask_outlives_a_prune_until_its_drop_is_answered() {
        let mut holding = Holding::default();
        let (eight, nine) = (WindowName::new("window-8"), WindowName::new("window-9"));
        assert!(holding.ask_to_reopen(&eight, Some(3), 3, script("p1")).is_some());
        assert!(holding.ask_to_reopen(&eight, None, 3, script("p1")).is_none());
        assert!(holding.ask_to_reopen(&nine, None, 4, script("p2")).is_some());

        assert_eq!(holding.not_reopening(&eight, 3, |_| true), Some(script("p1")));
        assert!(
            holding.ask_to_reopen(&eight, None, 4, script("p1")).is_none(),
            "the replay was not kept"
        );
    }

    /// A guarded ask that replaces an outdated one carries what it held back, and an unguarded
    /// one, which asks for the window itself, does not; the outdated ask's drop then withdraws
    /// nothing.
    #[test]
    fn an_ask_replacing_an_outdated_one_takes_over_what_it_held_back() {
        let mut holding = Holding::default();
        let eight = WindowName::new("window-8");
        assert!(holding.ask_to_reopen(&eight, Some(3), 3, script("p1")).is_some());
        assert!(holding.ask_to_reopen(&eight, None, 3, script("p1")).is_none());
        assert!(holding.ask_to_reopen(&eight, Some(4), 4, script("p2")).is_some());
        assert_eq!(holding.not_reopening(&eight, 3, |_| true), None);
        assert_eq!(holding.not_reopening(&eight, 4, |_| true), Some(script("p1")));

        let mut holding = Holding::default();
        assert!(holding.ask_to_reopen(&eight, Some(3), 3, script("p1")).is_some());
        assert!(holding.ask_to_reopen(&eight, None, 3, script("p1")).is_none());
        assert_eq!(holding.ask_to_reopen(&eight, None, 4, script("p3")), Some(script("p3")));
        assert_eq!(holding.not_reopening(&eight, 3, |_| true), None);
    }

    /// A replay the caller turns down leaves no reservation behind, so the next ask goes out.
    #[test]
    fn a_turned_down_replay_holds_back_nothing() {
        let mut holding = Holding::default();
        let eight = WindowName::new("window-8");
        assert!(holding.ask_to_reopen(&eight, Some(3), 3, script("p1")).is_some());
        assert!(holding.ask_to_reopen(&eight, None, 3, script("p1")).is_none());
        assert_eq!(holding.not_reopening(&eight, 3, |_| false), None);
        assert!(holding.ask_to_reopen(&eight, None, 4, script("p1")).is_some());
    }

    /// An ask naming a pane to show is not displaced by a later one naming none, and of two
    /// naming a pane the later wins.
    #[test]
    fn the_latest_pane_to_show_wins_over_none() {
        let mut holding = Holding::default();
        let eight = WindowName::new("window-8");
        assert!(holding.ask_to_reopen(&eight, Some(3), 3, script("p1")).is_some());
        assert!(holding.ask_to_reopen(&eight, None, 3, script("p1")).is_none());
        assert!(holding.ask_to_reopen(&eight, None, 3, script("p2")).is_none());
        assert!(holding.ask_to_reopen(&eight, None, 3, workspace()).is_none());
        assert_eq!(holding.not_reopening(&eight, 3, |_| true), Some(script("p2")));
    }

    /// An ask naming no pane that replaces an outdated one is sent onto the pane the outdated
    /// one held back.
    #[test]
    fn a_replacing_ask_naming_no_pane_opens_onto_the_held_back_one() {
        let mut holding = Holding::default();
        let eight = WindowName::new("window-8");
        assert!(holding.ask_to_reopen(&eight, Some(3), 3, script("p1")).is_some());
        assert!(holding.ask_to_reopen(&eight, None, 3, script("p1")).is_none());
        assert_eq!(holding.ask_to_reopen(&eight, None, 4, workspace()), Some(script("p1")));
        assert_eq!(holding.not_reopening(&eight, 3, |_| true), None);
    }
}
