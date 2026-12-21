//! The link rule cards a plugin's function loads (`preview.load`).
//!
//! A hover draws the rule's own card at once, on the main thread, and only queues the load. The
//! function runs once the pointer has rested on the match, on a thread that may wait for it, and
//! its answer reaches a card only through [`overlays::link_loaded`], which draws nothing for a
//! match the pointer has left.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::intent::PluginLinkClick;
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

struct Kept {
    card: Option<Card>,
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
    running: HashSet<Wanted>,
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
    fn kept(&mut self, wanted: &Wanted, now: Instant) -> Option<Option<Card>> {
        self.kept.retain(|key, kept| kept.until > now && key.generation == wanted.generation);
        self.kept.get(wanted).map(|kept| kept.card.clone())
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
        if self.running.contains(wanted) {
            return false;
        }
        if self.running.len() >= MAX_RUNNING {
            self.held.push_back((handle.to_string(), wanted.clone()));
            return false;
        }
        self.running.insert(wanted.clone())
    }
}

/// The card a load brought for this match and is still kept.
pub(crate) fn kept(wanted: &Wanted) -> Option<Option<Card>> {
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
        // Hovers rest for the same time, so they come due in the order they arrive.
        for rested in receiver {
            std::thread::sleep(rested.at.saturating_duration_since(Instant::now()));
            due(&rested.handle, rested.wanted);
        }
    });
    match spawned {
        Ok(_) => {
            let _ = resting.send(rested);
            loads.resting = Some(resting);
        }
        Err(error) => {
            drop(loads);
            overlays::link_loaded(&rested.wanted, &Err(format!("no thread to wait on: {error}")));
        }
    }
}

fn due(handle: &str, wanted: Wanted) {
    if !overlays::link_awaits(handle) {
        return;
    }
    let mut loads = poison::lock(&LOADS, "link-loads");
    if let Some(card) = loads.kept(&wanted, Instant::now()) {
        drop(loads);
        overlays::link_loaded(&wanted, &Ok(card));
        return;
    }
    if loads.begin(handle, &wanted) {
        let epoch = loads.epoch;
        drop(loads);
        start(wanted, epoch);
    }
}

fn start(wanted: Wanted, epoch: u64) {
    let spawned = std::thread::Builder::new().name("zeno-link-load".into()).spawn({
        let wanted = wanted.clone();
        move || {
            let started = Instant::now();
            let loaded = link_rules::load(
                &wanted.plugin,
                &wanted.rule,
                PluginLinkClick {
                    pane: zeno_core::mirror::backend::PaneId::new(&wanted.pane),
                    daemon: zeno_core::composition::DaemonId::new(&wanted.daemon),
                    text: wanted.text.clone(),
                    captures: wanted.captures.clone(),
                },
            );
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
        finished(&wanted, epoch, &Err(format!("no thread to load on: {error}")));
    }
}

fn finished(wanted: &Wanted, epoch: u64, loaded: &Loaded) {
    let held = {
        let mut loads = poison::lock(&LOADS, "link-loads");
        if loads.epoch != epoch {
            return;
        }
        loads.running.remove(wanted);
        if let Ok(card) = loaded {
            loads.keep(wanted, card.clone(), Instant::now());
        }
        std::mem::take(&mut loads.held)
    };
    overlays::link_loaded(wanted, loaded);
    for (handle, wanted) in held {
        due(&handle, wanted);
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
        assert_eq!(loads.kept(&issue, now), Some(None));
        assert_eq!(loads.kept(&issue, now + Duration::from_secs(1)), None);

        loads.keep(&issue, None, now);
        assert_eq!(loads.kept(&wanted("REF-1", "two", 1000), now), None);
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
        assert_eq!(loads.kept(&soonest, now), None);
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
    }
}
