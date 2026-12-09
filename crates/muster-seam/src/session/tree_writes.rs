//! Writes of a spanning tab's tree, one worker per machine, so that a machine slow to answer
//! holds up nothing but its own copy.
//!
//! A tab spanning machines keeps a copy of its whole tree on each of them, and every change is
//! written to every copy. Written in turn, on the thread that asked, one machine whose SSH link
//! stalled made the others wait out its ten-second timeout: a divider dragged between a local
//! pane and a devenv pane stayed put until the devenv's write gave up, and the local daemon's own
//! events were not published until its catch-up write to the devenv had too (kan a_3B5sx5Bnh).
//!
//! So each machine has a worker of its own, started when it is first owed a write and ended once
//! it owes none. It is owed two kinds of thing, both kept by tab so a burst of changes to one tab
//! costs one write rather than one per change:
//!
//! - **A write somebody is waiting for**, worked out from a change asked of the tab. The caller
//!   is answered by the first machine to take it; a newer one for the same tab replaces one not
//!   yet sent, unless both were worked out from the same generation of this machine's copy. Then
//!   the older one stays and the newer one is declined here: another machine may already have
//!   taken the older one, and this one taking the newer would leave two copies at the same
//!   generation with different trees, of which the merge keeps one.
//! - **A tab whose copy is behind**, from the merge that runs on every change a machine reports.
//!   The write is worked out again when it is sent, from the copies as they are then, so it is
//!   never staler than the moment it goes and every generation check stays the daemon's.
//!
//! A machine that does not answer is asked again while it is still connected: the write may not
//! have landed, and nothing else would notice that it had not.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use muster_core::composition::DaemonId;
use muster_core::diagnostics::{log, poison};
use muster_core::fields;
use muster_core::intent::{BackendChannel, BackendIntent, Outcome, Refusal};
use muster_core::mirror::Health;
use muster_core::mirror::backend::TabId;
use muster_core::spanning;

use super::spanning_tabs::catch_up_write;
use super::{SESSION, submit_on};

/// How long a worker waits before asking a machine again about a write it did not answer.
///
/// Short, because the ask itself is what takes the time on a stalled link, and a machine
/// that refuses to be reached returns at once only when its connection has gone - which a
/// reconnect's own catch-up covers, and which this checks before asking again.
const AGAIN_AFTER: Duration = Duration::from_millis(250);

/// What a waiting caller is told about its write to one machine.
pub(super) type Answer = Result<Outcome, Refusal>;

/// A write worked out from a change, and who is waiting for it.
pub(super) struct Wanted {
    pub(super) write: spanning::Write,
    /// Read under the same lock as the tree the write was worked out from, so a daemon name a
    /// later session reuses is never sent an older session's tree.
    pub(super) channel: Arc<dyn BackendChannel>,
    pub(super) reply: Option<Sender<Answer>>,
}

/// A write somebody may be waiting for, which can be told it was replaced before it was sent.
pub(super) trait Waited {
    /// The generation of this machine's copy the write was worked out from.
    fn based_on(&self) -> u64;
    /// Tells whoever waits that this machine will not be sent the write.
    fn declined(self, why: &str);
}

impl Waited for Wanted {
    fn based_on(&self) -> u64 {
        self.write.based_on
    }

    /// Refused rather than answered as taken: the write carried a change the one sent in its
    /// place may not, and a caller told it was taken would not ask again.
    fn declined(self, why: &str) {
        if let Some(reply) = self.reply {
            let _ = reply.send(Err(Refusal::Declined(why.into())));
        }
    }
}

/// What one machine is owed, by tab.
pub(super) struct Owed<W = Wanted> {
    wanted: BTreeMap<TabId, W>,
    behind: BTreeSet<TabId>,
}

impl<W> Default for Owed<W> {
    fn default() -> Self {
        Owed { wanted: BTreeMap::new(), behind: BTreeSet::new() }
    }
}

/// One thing a worker is to do next.
pub(super) enum Next<W = Wanted> {
    Wanted(TabId, W),
    Behind(TabId),
}

impl<W: Waited> Owed<W> {
    /// Keeps `wanted` for its tab in place of one not yet sent, telling whoever waited on the
    /// one it replaces - unless both were worked out from the same generation, when the one
    /// already kept stays and `wanted` is declined.
    pub(super) fn want(&mut self, tab: TabId, wanted: W) {
        match self.wanted.get(&tab) {
            Some(kept) if kept.based_on() == wanted.based_on() => wanted.declined(
                "an arrangement worked out from the same state of the tab is still on its way \
                 to this machine, and this one would be refused behind it",
            ),
            _ => {
                if let Some(replaced) = self.wanted.insert(tab, wanted) {
                    replaced.declined(
                        "a newer arrangement of the tab replaced this one before it was sent",
                    );
                }
            }
        }
    }

    pub(super) fn behind(&mut self, tab: TabId) {
        self.behind.insert(tab);
    }

    /// Writes somebody is waiting for first, because they carry a change and the rest only
    /// carry the copies forward.
    pub(super) fn next(&mut self) -> Option<Next<W>> {
        if let Some((tab, wanted)) = self.wanted.pop_first() {
            return Some(Next::Wanted(tab, wanted));
        }
        self.behind.pop_first().map(Next::Behind)
    }
}

/// One machine's worker and what it is owed.
struct Writer {
    daemon: DaemonId,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    owed: Owed,
    /// A worker thread is draining `owed`; when false, the next thing owed starts one.
    running: bool,
    /// The machine was let go of, or the session ended: nothing more is sent.
    closed: bool,
}

/// Every machine's worker, held by the session so that a session's end closes them.
///
/// Each writer's lock is a leaf: nothing is called while it is held, so it may be taken under
/// `SESSION`, which is where it is reached from.
#[derive(Default)]
pub(super) struct Writers {
    by_daemon: BTreeMap<DaemonId, Arc<Writer>>,
}

impl std::fmt::Debug for Writers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.by_daemon.keys()).finish()
    }
}

impl Writers {
    /// Owes `daemon` the write in `wanted`, for `tab`.
    pub(super) fn want(&mut self, daemon: &DaemonId, tab: TabId, wanted: Wanted) {
        self.owe(daemon, |owed| owed.want(tab, wanted));
    }

    /// Owes `daemon` a catch-up of its copy of `tab`, worked out when it is sent.
    pub(super) fn behind(&mut self, daemon: &DaemonId, tab: TabId) {
        self.owe(daemon, |owed| owed.behind(tab));
    }

    /// Stops writing to `daemon`, answering anybody still waiting on it.
    pub(super) fn close(&mut self, daemon: &DaemonId) {
        if let Some(writer) = self.by_daemon.remove(daemon) {
            writer.close();
        }
    }

    fn owe(&mut self, daemon: &DaemonId, owe: impl FnOnce(&mut Owed)) {
        let writer = self.by_daemon.entry(daemon.clone()).or_insert_with(|| {
            Arc::new(Writer { daemon: daemon.clone(), state: Mutex::new(State::default()) })
        });
        let start = {
            let mut state = poison::lock(&writer.state, "tree-writer");
            owe(&mut state.owed);
            !std::mem::replace(&mut state.running, true)
        };
        if start {
            let writer = Arc::clone(writer);
            let spawned = std::thread::Builder::new()
                .name(format!("muster-tree-writes-{daemon}"))
                .spawn(move || writer.drain());
            if let Err(error) = spawned {
                poison::lock(&self.by_daemon[daemon].state, "tree-writer").running = false;
                log::warn(
                    "tab.layout.writer_unstarted",
                    fields! {
                        "daemon" => daemon.to_string(),
                        "error" => error.to_string(),
                        "impact" => "this machine's copies of tabs spanning machines are not \
                                     written until something else asks for a write to it",
                        "check" => "how many threads this process has; the system refused one",
                    },
                );
            }
        }
    }
}

impl Drop for Writers {
    fn drop(&mut self) {
        for writer in self.by_daemon.values() {
            writer.close();
        }
    }
}

impl Writer {
    fn close(&self) {
        let owed = {
            let mut state = poison::lock(&self.state, "tree-writer");
            state.closed = true;
            std::mem::take(&mut state.owed)
        };
        for wanted in owed.wanted.into_values() {
            if let Some(reply) = wanted.reply {
                let _ = reply.send(Err(Refusal::Declined(format!(
                    "this window stopped following {}, so the tab's copy there was not written",
                    self.daemon
                ))));
            }
        }
    }

    fn drain(&self) {
        loop {
            let next = {
                let mut state = poison::lock(&self.state, "tree-writer");
                let Some(next) = state.owed.next().filter(|_| !state.closed) else {
                    state.running = false;
                    return;
                };
                next
            };
            let (tab, answer) = match next {
                Next::Wanted(tab, wanted) => {
                    let answer = send(&self.daemon, &tab, wanted.channel.as_ref(), wanted.write);
                    if let Some(reply) = wanted.reply {
                        let _ = reply.send(answer.clone());
                    }
                    (tab, answer)
                }
                Next::Behind(tab) => match catch_up_write(&self.daemon, &tab) {
                    Some((channel, write)) => {
                        let answer = send(&self.daemon, &tab, channel.as_ref(), write);
                        (tab, answer)
                    }
                    None => continue,
                },
            };
            if matches!(answer, Err(Refusal::Unanswered { .. })) && self.still_answering() {
                std::thread::sleep(AGAIN_AFTER);
                poison::lock(&self.state, "tree-writer").owed.behind(tab);
            }
        }
    }

    /// Whether this machine's connection is still up, so that a write it did not answer is
    /// worth asking again rather than leaving to the catch-up a reconnect runs.
    fn still_answering(&self) -> bool {
        let session = poison::lock(&SESSION, "session");
        session.backends.get(&self.daemon).is_some_and(|backend| {
            poison::lock(&backend.mirror, "mirror").health() == Health::Connected
        })
    }
}

/// Writes `write` to `daemon`'s copy of `tab` through `channel`, and logs a refusal.
pub(super) fn send(
    daemon: &DaemonId,
    tab: &TabId,
    channel: &dyn BackendChannel,
    write: spanning::Write,
) -> Answer {
    let generation = write.generation;
    let intent = BackendIntent::SetTabTree {
        tab: tab.clone(),
        layout: write.layout,
        zoomed: write.zoomed,
        generation: write.generation,
        based_on: write.based_on,
        based_on_local_float_revision: write.based_on_local_float_revision,
    };
    let answer = submit_on(channel, &intent);
    if let Err(refusal) = &answer {
        log::warn(
            "tab.layout.write_refused",
            fields! {
                "daemon" => daemon.to_string(),
                "tab" => tab.to_string(),
                "generation" => generation.to_string(),
                "detail" => refusal.to_string(),
                "impact" => "this machine's copy of the tab's tree stays behind the window's \
                             for now; the window still draws the merged tree, and a window \
                             that can reach only this machine draws its older copy",
                "check" => "a refusal naming an older tree or a pane opened or closed is \
                            ordinary and is followed by a write that is taken; one that \
                            repeats for the same tab is a bug in the merge or the daemon's \
                            checks, and the daemon's log holds its side. One that did not \
                            answer is asked again while the machine stays connected",
            },
        );
    }
    answer
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    /// A write as the queue sees it: which one it was, the generation it was worked out from,
    /// and who is told when it is declined.
    struct Stand(u64, u64, Option<Sender<u64>>);

    impl Waited for Stand {
        fn based_on(&self) -> u64 {
            self.1
        }

        fn declined(self, _why: &str) {
            if let Some(told) = self.2 {
                let _ = told.send(self.0);
            }
        }
    }

    #[test]
    fn a_newer_write_for_a_tab_replaces_one_not_yet_sent_and_its_caller_is_told() {
        let mut owed = Owed::default();
        let (older, told) = mpsc::channel();
        owed.want(TabId::new("t1"), Stand(1, 4, Some(older)));
        owed.want(TabId::new("t1"), Stand(2, 5, None));

        assert_eq!(told.try_recv(), Ok(1), "a caller whose write was replaced waits for nothing");
        let Some(Next::Wanted(tab, kept)) = owed.next() else {
            panic!("the newer write is owed");
        };
        assert_eq!((tab, kept.0), (TabId::new("t1"), 2));
        assert!(owed.next().is_none(), "one write per tab, not one per change");
    }

    #[test]
    fn a_write_from_the_same_generation_as_one_not_yet_sent_is_declined_and_the_first_kept() {
        // Another machine may already have taken the first. This one taking the second would
        // leave two copies at one generation with different trees.
        let mut owed = Owed::default();
        let (newer, told) = mpsc::channel();
        owed.want(TabId::new("t1"), Stand(1, 4, None));
        owed.want(TabId::new("t1"), Stand(2, 4, Some(newer)));

        assert_eq!(told.try_recv(), Ok(2), "the newer write's caller is told at once");
        let Some(Next::Wanted(_, kept)) = owed.next() else {
            panic!("the first write is still owed");
        };
        assert_eq!(kept.0, 1);
    }

    #[test]
    fn a_tab_behind_is_owed_once_and_after_every_wanted_write() {
        let mut owed = Owed::default();
        owed.behind(TabId::new("t1"));
        owed.behind(TabId::new("t1"));
        owed.want(TabId::new("t2"), Stand(3, 0, None));

        assert!(matches!(owed.next(), Some(Next::Wanted(tab, _)) if tab == TabId::new("t2")));
        assert!(matches!(owed.next(), Some(Next::Behind(tab)) if tab == TabId::new("t1")));
        assert!(owed.next().is_none());
    }
}
