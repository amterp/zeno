//! The link rule cards a plugin's function loads (`preview.load`).
//!
//! A hover draws the rule's own card at once, on the main thread, and only queues the load. The
//! function runs once the pointer has rested on the match, on a thread that may wait for it, and
//! its answer reaches a card only through [`overlays::link_loaded`], which draws nothing for a
//! match the pointer has left.

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::overlay::{Card, PreviewLoad};

use super::{link_rules, overlays};

const MAX_RUNNING: usize = 4;
const MAX_KEPT: usize = 128;

/// One card a plugin can load. The pane is part of it because the function is told the pane, and
/// the same text can mean another thing in another directory.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Wanted {
    /// The plugin code and settings the rule came from.
    pub(crate) generation: String,
    pub(crate) plugin: String,
    pub(crate) rule: String,
    pub(crate) daemon: String,
    pub(crate) pane: String,
    pub(crate) text: Vec<u8>,
    pub(crate) captures: Vec<Option<Vec<u8>>>,
    pub(crate) cache_ms: u32,
}

/// What a load came to: the plugin's card, none when it had nothing to show, or a failure.
pub(crate) type Loaded = Result<Option<Card>, String>;

/// A loaded card that is still good, or that the plugin had nothing to show.
#[derive(Clone)]
pub(crate) struct Kept {
    pub(crate) card: Option<Card>,
    until: Instant,
}

struct Rested {
    at: Instant,
    handle: String,
    wanted: Wanted,
}

#[derive(Default)]
struct Loads {
    kept: HashMap<Wanted, Kept>,
    /// The loads under way, each with the hovers it answers. A hover that comes once a load has
    /// ended is never among them, so an ended load cannot answer for the one that follows it.
    running: HashMap<Wanted, Vec<String>>,
    /// Hovers that found [`MAX_RUNNING`] loads under way, oldest first.
    held: VecDeque<(String, Wanted)>,
    resting: Option<mpsc::Sender<Rested>>,
    /// Counts the times everything was put back, so that a load begun before one is dropped.
    epoch: u64,
}

static LOADS: LazyLock<Mutex<Loads>> = LazyLock::new(|| Mutex::new(Loads::default()));

/// Puts everything back as a fresh process has it.
pub(crate) fn forget() {
    let mut loads = poison::lock(&LOADS, "link-loads");
    *loads = Loads { epoch: loads.epoch + 1, ..Loads::default() };
}

impl Loads {
    fn kept(&mut self, wanted: &Wanted, now: Instant) -> Option<Kept> {
        self.kept.retain(|key, kept| kept.until > now && key.generation == wanted.generation);
        self.kept.get(wanted).cloned()
    }

    fn keep(&mut self, wanted: &Wanted, card: Option<Card>, now: Instant) {
        if wanted.cache_ms == 0 {
            return;
        }
        if self.kept.len() >= MAX_KEPT
            && let Some(soonest) =
                self.kept.iter().min_by_key(|(_, kept)| kept.until).map(|(key, _)| key.clone())
        {
            self.kept.remove(&soonest);
        }
        let cache_ms = wanted.cache_ms.min(PreviewLoad::MAX_CACHE_MS);
        let until = now + Duration::from_millis(cache_ms.into());
        self.kept.insert(wanted.clone(), Kept { card, until });
    }

    /// Takes a place for `wanted`, or holds the hover until one is free. False when nothing is to
    /// be started: it is held, or the same load is under way and answers this hover too.
    fn begin(&mut self, handle: &str, wanted: &Wanted) -> bool {
        if let Some(handles) = self.running.get_mut(wanted) {
            handles.push(handle.to_string());
            return false;
        }
        if self.running.len() >= MAX_RUNNING {
            self.held.push_back((handle.to_string(), wanted.clone()));
            return false;
        }
        self.running.insert(wanted.clone(), vec![handle.to_string()]);
        true
    }

    /// Frees the place of a load that ended, and names the hovers it answers.
    fn end(&mut self, wanted: &Wanted) -> Vec<String> {
        self.running.remove(wanted).unwrap_or_default()
    }
}

/// The card a load brought for this match and is still kept.
pub(crate) fn kept(wanted: &Wanted) -> Option<Kept> {
    poison::lock(&LOADS, "link-loads").kept(wanted, Instant::now())
}

/// Loads `wanted` for the hover `handle` once the pointer has rested for `delay`
/// (`[plugin_ui] link_preview_delay_ms`). Never waits.
pub(crate) fn rest(handle: String, wanted: Wanted, delay: Duration) {
    let mut rested = Rested { at: Instant::now() + delay, handle, wanted };
    let mut loads = poison::lock(&LOADS, "link-loads");
    if let Some(resting) = &loads.resting {
        match resting.send(rested) {
            Ok(()) => return,
            Err(mpsc::SendError(unsent)) => rested = unsent,
        }
    }
    let (resting, receiver) = mpsc::channel::<Rested>();
    let spawned = std::thread::Builder::new().name("zeno-link-rest".into()).spawn(move || {
        wait_out(&receiver, |rested| due(&rested.handle, &rested.wanted));
    });
    match spawned {
        Ok(_) => {
            let _ = resting.send(rested);
            loads.resting = Some(resting);
        }
        Err(error) => {
            drop(loads);
            let failed = Err(format!("no thread to wait on: {error}"));
            overlays::link_loaded(&[rested.handle], &failed);
        }
    }
}

/// Hands on each hover once it has rested. A shorter delay set while an earlier hover rests is
/// not held up by it.
fn wait_out(hovers: &mpsc::Receiver<Rested>, mut due: impl FnMut(Rested)) {
    let mut resting: Vec<Rested> = Vec::new();
    loop {
        let arrived = match resting.iter().map(|rested| rested.at).min() {
            Some(at) => hovers.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => hovers.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match arrived {
            Ok(rested) => resting.push(rested),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        let now = Instant::now();
        let (over, left) = resting.into_iter().partition(|rested| rested.at <= now);
        resting = left;
        Vec::into_iter(over).for_each(&mut due);
    }
}

fn due(handle: &str, wanted: &Wanted) {
    if !overlays::link_awaits(handle) {
        return;
    }
    let mut loads = poison::lock(&LOADS, "link-loads");
    if let Some(kept) = loads.kept(wanted, Instant::now()) {
        drop(loads);
        overlays::link_loaded(&[handle.to_string()], &Ok(kept.card));
        return;
    }
    if loads.begin(handle, wanted) {
        let epoch = loads.epoch;
        drop(loads);
        start(wanted, epoch);
    }
}

fn start(wanted: &Wanted, epoch: u64) {
    let spawned = std::thread::Builder::new().name("zeno-link-load".into()).spawn({
        let wanted = wanted.clone();
        move || {
            let started = Instant::now();
            let loaded = link_rules::load(&wanted);
            log::info(
                "link.preview.loaded",
                fields! {
                    "plugin" => wanted.plugin.clone(),
                    "rule" => wanted.rule.clone(),
                    "took_ms" => started.elapsed().as_millis(),
                    "error" => loaded.as_ref().err().cloned().unwrap_or_default(),
                },
            );
            finished(&wanted, epoch, &loaded);
        }
    });
    if let Err(error) = spawned {
        finished(wanted, epoch, &Err(format!("no thread to load on: {error}")));
    }
}

fn finished(wanted: &Wanted, epoch: u64, loaded: &Loaded) {
    let (handles, held) = {
        let mut loads = poison::lock(&LOADS, "link-loads");
        if loads.epoch != epoch {
            return;
        }
        let handles = loads.end(wanted);
        if let Ok(card) = loaded {
            loads.keep(wanted, card.clone(), Instant::now());
        }
        (handles, std::mem::take(&mut loads.held))
    };
    overlays::link_loaded(&handles, loaded);
    for (handle, wanted) in held {
        due(&handle, &wanted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(text: &str, generation: &str, cache_ms: u32) -> Wanted {
        Wanted {
            generation: generation.into(),
            plugin: "tracker".into(),
            rule: "issue".into(),
            daemon: "local".into(),
            pane: "p1".into(),
            text: text.into(),
            captures: Vec::new(),
            cache_ms,
        }
    }

    #[test]
    fn a_kept_card_ends_with_its_time_and_with_the_plugins_code() {
        let mut loads = Loads::default();
        let now = Instant::now();
        let issue = wanted("REF-1", "one", 1000);
        loads.keep(&issue, None, now);
        assert!(loads.kept(&issue, now).is_some_and(|kept| kept.card.is_none()));
        assert!(loads.kept(&issue, now + Duration::from_secs(1)).is_none());

        loads.keep(&issue, None, now);
        assert!(loads.kept(&wanted("REF-1", "two", 1000), now).is_none());
        assert!(loads.kept.is_empty(), "the old code's cards are dropped");

        loads.keep(&wanted("REF-1", "two", 0), None, now);
        assert!(loads.kept.is_empty(), "cache_ms = 0 keeps nothing");
    }

    #[test]
    fn the_cache_drops_what_ends_soonest_once_it_is_full() {
        let mut loads = Loads::default();
        let now = Instant::now();
        let soonest = wanted("soonest", "one", 1000);
        loads.keep(&soonest, None, now);
        for at in 0..MAX_KEPT {
            loads.keep(&wanted(&format!("REF-{at}"), "one", 2000), None, now);
        }
        assert_eq!(loads.kept.len(), MAX_KEPT);
        assert!(loads.kept(&soonest, now).is_none());
    }

    #[test]
    fn one_load_answers_every_hover_on_the_same_match_and_the_rest_wait_for_a_place() {
        let mut loads = Loads::default();
        for at in 0..MAX_RUNNING {
            assert!(loads.begin("h", &wanted(&format!("REF-{at}"), "one", 0)));
        }
        assert!(!loads.begin("again", &wanted("REF-0", "one", 0)));
        assert!(loads.held.is_empty());
        assert!(!loads.begin("late", &wanted("REF-99", "one", 0)));
        assert_eq!(loads.held.len(), 1);
        assert_eq!(loads.end(&wanted("REF-0", "one", 0)), ["h", "again"]);
    }

    #[test]
    fn a_load_that_ended_answers_no_hover_that_came_after_it() {
        let mut loads = Loads::default();
        let issue = wanted("REF-1", "one", 0);
        assert!(loads.begin("first", &issue));
        let answered = loads.end(&issue);
        assert!(loads.begin("second", &issue), "nothing was kept, so it is loaded again");
        assert_eq!(answered, ["first"]);
        assert_eq!(loads.end(&issue), ["second"]);
    }

    #[test]
    fn a_shorter_delay_is_not_held_up_by_a_hover_still_resting() {
        let (hovers, receiver) = mpsc::channel();
        let (rested, handles) = mpsc::channel();
        std::thread::spawn(move || {
            wait_out(&receiver, |hover| rested.send(hover.handle).unwrap());
        });
        for (handle, delay) in [("long", Duration::from_mins(10)), ("short", Duration::ZERO)] {
            let wanted = wanted(handle, "one", 0);
            hovers
                .send(Rested { at: Instant::now() + delay, handle: handle.into(), wanted })
                .unwrap();
        }
        assert_eq!(handles.recv_timeout(Duration::from_secs(30)).as_deref(), Ok("short"));
    }
}
