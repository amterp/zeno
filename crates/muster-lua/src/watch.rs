//! Watches: functions the runtime runs whenever something they read may have changed
//! (`docs/contracts.md`, section 5.5). This is which runs are owed and when; the runtime runs
//! them.

use std::collections::{BTreeMap, BTreeSet};

use mlua::Function;

use crate::breaker::Breaker;
use crate::filter::Filter;
use crate::host::{Json, Kind, Observation, Subject, World};
use crate::plugin::Pattern;

/// How much one run may ask for with `muster.again`.
pub(crate) const AGAIN_PANES: usize = 16;
pub(crate) const AGAIN_FILTERS: usize = 4;
/// How many times one run's intents may each ask for a later run before the latest is dropped.
const RETRY_TIMES: usize = 64;

/// What one run asked for with `muster.again`: each is good for one more run.
#[derive(Default)]
struct Asked {
    at_ms: Option<u64>,
    /// Other panes whose change runs this one again.
    panes: BTreeSet<String>,
    /// Filters, each with the panes it matched when it was last compared.
    filters: Vec<(Filter, BTreeSet<String>)>,
}

/// A run of a watch is for one pane, or for none when the watch has no filter.
type Run = Option<String>;

pub(crate) struct Watch {
    patterns: Vec<Pattern>,
    /// None for `muster.watch`, which runs once and for no pane.
    filter: Option<Filter>,
    pub(crate) label: String,
    pub(crate) at: String,
    pub(crate) func: Function,
    pub(crate) breaker: Breaker,
    /// The panes the filter matched when it was last compared.
    matching: BTreeSet<String>,
    marked: BTreeSet<Run>,
    asked: BTreeMap<Run, Asked>,
    /// When the intents each run submitted may be tried again.
    retry_at_ms: BTreeMap<Run, BTreeSet<u64>>,
}

fn matching(filter: &Filter, world: &World) -> BTreeSet<String> {
    let home = world.machine.home.as_str();
    let matched = world.panes.iter().filter(|pane| filter.matches(pane, home));
    matched.map(|pane| pane.record.pane.clone()).collect()
}

impl Watch {
    pub(crate) fn new(
        patterns: Vec<Pattern>,
        filter: Option<Filter>,
        label: String,
        at: String,
        func: Function,
    ) -> Watch {
        Watch {
            patterns,
            filter,
            label,
            at,
            func,
            breaker: Breaker::default(),
            matching: BTreeSet::new(),
            marked: BTreeSet::new(),
            asked: BTreeMap::new(),
            retry_at_ms: BTreeMap::new(),
        }
    }

    pub(crate) fn has_panes(&self) -> bool {
        self.filter.is_some()
    }

    pub(crate) fn hears(&self, kind: &str) -> bool {
        self.patterns.iter().any(|pattern| pattern.matches(kind))
    }

    /// Whether a run for `pane` is one this watch makes, as the world stands.
    pub(crate) fn runs_for(&self, pane: Option<&str>, world: &World) -> bool {
        match (&self.filter, pane) {
            (None, None) => true,
            (Some(filter), Some(pane)) => world
                .panes
                .iter()
                .any(|open| open.record.pane == pane && filter.matches(open, &world.machine.home)),
            _ => false,
        }
    }

    /// Owes a run for everything the watch is for.
    pub(crate) fn mark_all(&mut self, world: &World) {
        match &self.filter {
            None => {
                self.marked.insert(None);
            }
            Some(filter) => {
                self.matching = matching(filter, world);
                self.marked.extend(self.matching.iter().cloned().map(Some));
                let gone: Vec<Run> =
                    self.asked.keys().chain(self.retry_at_ms.keys()).cloned().collect();
                for run in gone {
                    if run.as_ref().is_some_and(|pane| !self.matching.contains(pane)) {
                        self.drop_run(&run);
                    }
                }
            }
        }
    }

    pub(crate) fn mark(&mut self, run: Run) {
        self.marked.insert(run);
    }

    /// The runs owed, in the order they are made: no pane first, then the panes by id.
    pub(crate) fn take_marked(&mut self) -> Vec<Run> {
        std::mem::take(&mut self.marked).into_iter().collect()
    }

    /// A run begins with nothing asked.
    pub(crate) fn begin(&mut self, run: &Run) {
        self.asked.remove(run);
    }

    fn drop_run(&mut self, run: &Run) {
        self.marked.remove(run);
        self.asked.remove(run);
        self.retry_at_ms.remove(run);
    }

    /// Takes one accepted change: owes the runs it calls for, and follows which panes the
    /// filter matches. `world` is how things stand after the change.
    pub(crate) fn observe(&mut self, observation: &Observation, world: &World) {
        let about = match &observation.subject {
            Subject::Pane(pane) => Some(pane.as_str()),
            _ => None,
        };
        let link_up = observation.kind == Kind::MachineChanged
            && observation.body.get("state").and_then(Json::as_str) == Some("current");
        let everything = link_up
            || matches!(observation.kind, Kind::Resync | Kind::ConfigChanged | Kind::DaemonStarted);
        if everything {
            self.mark_all(world);
        } else if observation.kind == Kind::MachineChanged
            && let Some(filter) = &self.filter
        {
            let now = matching(filter, world);
            let gone: Vec<String> = self.matching.difference(&now).cloned().collect();
            for pane in gone {
                self.drop_run(&Some(pane));
            }
            self.matching = now;
        }
        let heard = self.hears(observation.kind_name());

        match (&self.filter, about) {
            (Some(filter), Some(pane)) => {
                let open = world.panes.iter().find(|open| open.record.pane == pane);
                let matches_now =
                    open.is_some_and(|open| filter.matches(open, &world.machine.home));
                let was_matching = self.matching.contains(pane);
                if matches_now && !was_matching {
                    self.matching.insert(pane.to_string());
                }
                // A pane that opens or reopens is run for, as one that starts to match is.
                if matches_now && (heard || !was_matching || observation.kind == Kind::PaneOpened) {
                    self.marked.insert(Some(pane.to_string()));
                }
                if !matches_now && was_matching {
                    self.matching.remove(pane);
                    self.drop_run(&Some(pane.to_string()));
                }
            }
            (Some(_), None) if heard => match &observation.subject {
                Subject::Group(group) => {
                    let members = world
                        .groups
                        .iter()
                        .filter(|kept| kept.record.group == *group)
                        .flat_map(|kept| &kept.record.members)
                        .filter_map(|member| {
                            world.pane(member).map(|pane| pane.record.pane.clone())
                        })
                        .filter(|pane| self.matching.contains(pane));
                    let members: Vec<String> = members.collect();
                    self.marked.extend(members.into_iter().map(Some));
                }
                _ => self.marked.extend(self.matching.iter().cloned().map(Some)),
            },
            (None, _) if heard => {
                self.marked.insert(None);
            }
            _ => {}
        }

        self.observe_asked(observation, about, world);
    }

    /// Owes a run to each one that asked, with `muster.again`, to hear of this change.
    fn observe_asked(&mut self, observation: &Observation, about: Option<&str>, world: &World) {
        let link = observation.kind == Kind::MachineChanged;
        if about.is_none() && !link {
            return;
        }
        let link_daemon = observation.body.get("daemon").and_then(Json::as_str);
        let daemon_of = |pane: &str| {
            let record = world.panes.iter().find(|open| open.record.pane == pane)?;
            record.record.source.as_ref().map(|source| source.daemon.as_str())
        };
        let mut owed = Vec::new();
        for (run, asked) in &mut self.asked {
            let mut wanted = asked.panes.iter().any(|pane| match about {
                Some(about) => about == pane,
                // A pane this daemon no longer mirrors is on the machine whose link changed.
                None => daemon_of(pane).is_none_or(|daemon| Some(daemon) == link_daemon),
            });
            for (filter, matched) in &mut asked.filters {
                let now = matching(filter, world);
                if *matched != now || about.is_some_and(|about| now.contains(about)) {
                    wanted = true;
                }
                *matched = now;
            }
            if wanted {
                owed.push(run.clone());
            }
        }
        self.marked.extend(owed);
    }

    /// `muster.again{ at_ms }`: several keep the earliest.
    pub(crate) fn again_at(&mut self, run: &Run, at_ms: u64) {
        let asked = self.asked.entry(run.clone()).or_default();
        asked.at_ms = Some(asked.at_ms.map_or(at_ms, |earlier| earlier.min(at_ms)));
    }

    /// `muster.again{ pane }`.
    pub(crate) fn again_pane(&mut self, run: &Run, pane: String) -> Result<(), String> {
        let asked = self.asked.entry(run.clone()).or_default();
        if !asked.panes.contains(&pane) && asked.panes.len() >= AGAIN_PANES {
            return Err(format!(
                "muster.again: one run of a watch may ask to hear of {AGAIN_PANES} other panes"
            ));
        }
        asked.panes.insert(pane);
        Ok(())
    }

    /// `muster.again{ panes }`.
    pub(crate) fn again_filter(
        &mut self,
        run: &Run,
        filter: Filter,
        world: &World,
    ) -> Result<(), String> {
        let asked = self.asked.entry(run.clone()).or_default();
        if asked.filters.iter().any(|(held, _)| *held == filter) {
            return Ok(());
        }
        if asked.filters.len() >= AGAIN_FILTERS {
            return Err(format!(
                "muster.again: one run of a watch may ask with {AGAIN_FILTERS} filters"
            ));
        }
        let matched = matching(&filter, world);
        asked.filters.push((filter, matched));
        Ok(())
    }

    /// An intent a run submitted ended: the run is owed again now, and at the time a repeat of
    /// the intent would next be submitted.
    pub(crate) fn intent_ended(&mut self, run: Run, retry_at_ms: Option<u64>) {
        if let Some(at_ms) = retry_at_ms {
            self.retry_at(run.clone(), at_ms);
        }
        self.marked.insert(run);
    }

    pub(crate) fn retry_at(&mut self, run: Run, at_ms: u64) {
        let times = self.retry_at_ms.entry(run).or_default();
        if times.len() < RETRY_TIMES {
            times.insert(at_ms);
        }
    }

    /// The next time a run comes due by the clock.
    pub(crate) fn next_due_at_ms(&self) -> Option<u64> {
        let asked = self.asked.values().filter_map(|asked| asked.at_ms);
        let retries = self.retry_at_ms.values().filter_map(|times| times.first().copied());
        asked.chain(retries).min()
    }

    /// Owes each run whose time has come.
    pub(crate) fn come_due(&mut self, now_ms: u64) {
        for (run, asked) in &mut self.asked {
            if asked.at_ms.is_some_and(|at_ms| at_ms <= now_ms) {
                asked.at_ms = None;
                self.marked.insert(run.clone());
            }
        }
        for (run, times) in &mut self.retry_at_ms {
            let later = times.split_off(&now_ms.saturating_add(1));
            if !times.is_empty() {
                self.marked.insert(run.clone());
            }
            *times = later;
        }
        self.retry_at_ms.retain(|_, times| !times.is_empty());
    }
}
