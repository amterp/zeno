use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use muster_lua::host::{
    BannerAnswer, Clock, FakeClock, Json, Kind, Observation, PluginId, PluginIdentity, Settings,
    Subject, banner_answered,
};
use muster_lua::loader::{Layer, PluginSource};
use muster_lua::runtime::{LoadReport, PluginStatus};
use muster_lua::store::MemoryStore;
use muster_lua::testing::{FixturePane as Pane, RecordingHost};
use muster_lua::{Captured, Limits, Runtime};

pub(crate) struct Bench {
    pub(crate) runtime: Runtime,
    pub(crate) host: RecordingHost,
    pub(crate) clock: Arc<FakeClock>,
    pub(crate) store: MemoryStore,
    pub(crate) log: Captured,
    pub(crate) settings: Settings,
    limits: Limits,
}

pub(crate) fn plugin_in(layer: Layer, name: &str, init: &str) -> PluginSource {
    let manifest = format!("name = \"{name}\"\nversion = \"1.0.0\"\napi = \"0.3\"\n");
    PluginSource::in_memory(&manifest, &[("init.lua", init)], layer).unwrap()
}

pub(crate) fn plugin(name: &str, init: &str) -> PluginSource {
    plugin_in(Layer::Local, name, init)
}

/// Which plugin [`plugin`] makes.
pub(crate) fn local(name: &str) -> PluginIdentity {
    PluginIdentity { name: PluginId::new(name).unwrap(), source: "local".to_string() }
}

/// A plugin that counts the `pane.facts` it hears in its store, to show it still runs.
pub(crate) fn healthy() -> PluginSource {
    plugin(
        "healthy",
        "muster.on('pane.facts', function() \
           muster.store:set('heard', (muster.store:get('heard') or 0) + 1) end)",
    )
}

impl Bench {
    pub(crate) fn new() -> Bench {
        Bench::with(Limits::default(), MemoryStore::new())
    }

    pub(crate) fn with(limits: Limits, store: MemoryStore) -> Bench {
        let clock = Arc::new(FakeClock::new());
        let host = RecordingHost::with_clock(Arc::clone(&clock));
        let reads: Arc<dyn Clock> = clock.clone();
        let mut runtime =
            Runtime::new(Box::new(host.clone()), reads, Box::new(store.clone()), limits.clone());
        let log = runtime.capture_log();
        Bench { runtime, host, clock, store, log, settings: Settings::default(), limits }
    }

    /// Replaces the runtime with a new one over the same host and store, with nothing flushed
    /// first: what a daemon that was killed leaves its successor. The caller loads again.
    pub(crate) fn crash(&mut self) {
        let reads: Arc<dyn Clock> = self.clock.clone();
        self.runtime = Runtime::new(
            Box::new(self.host.clone()),
            reads,
            Box::new(self.store.clone()),
            self.limits.clone(),
        );
        self.log = self.runtime.capture_log();
    }

    /// A bench with one plugin loaded, which must load.
    pub(crate) fn running(init: &str) -> Bench {
        let mut bench = Bench::new();
        let reports = bench.load(&[plugin("subject", init)]);
        assert!(bench.loaded("subject"), "{reports:?}");
        bench
    }

    pub(crate) fn load(&mut self, sources: &[PluginSource]) -> Vec<LoadReport> {
        self.runtime.load(sources, &self.settings)
    }

    /// Turns `plugin` on or off for one pane, as a scoped `enabled` setting does.
    pub(crate) fn enable_for(&mut self, plugin: &str, pane: &Pane, enabled: bool) {
        let differs = serde_json::json!({ "enabled": enabled });
        let Json::Object(differs) = differs else { unreachable!() };
        self.settings
            .plugins
            .entry(plugin.to_string())
            .or_default()
            .panes
            .insert(pane.id.clone(), differs);
        self.runtime.configure(&self.settings);
    }

    /// Has a group's home keep the person's answer to a banner `plugin` raised, without telling
    /// the plugin: what a daemon whose feed dropped the answer is left with.
    pub(crate) fn keep_answer(
        &mut self,
        plugin: &PluginIdentity,
        pane: &Pane,
        entry: u64,
    ) -> BannerAnswer {
        let answer = BannerAnswer {
            operation: format!("asked:{}", pane.id),
            pane: Some(pane.id.clone()),
            data: Json::Null,
            group: "banners".to_string(),
            question: entry - 1,
            entry,
            answer: Some("Yes".to_string()),
            reply: None,
        };
        self.host.recorded().banner_answers.push((plugin.clone(), answer.clone()));
        answer
    }

    /// The person answers a banner `plugin` raised about `pane`, in entry `entry` of its group.
    pub(crate) fn answer(&mut self, plugin: &PluginIdentity, pane: &Pane, entry: u64) {
        let answer = self.keep_answer(plugin, pane, entry);
        self.runtime.deliver(banner_answered(plugin, &answer, self.now_ms()));
    }

    /// Has the daemon forget a closed pane, as it does once the pane can no longer be reopened.
    pub(crate) fn forget(&mut self, pane: &Pane) {
        self.host.recorded().world.closed.retain(|closed| closed != &pane.id);
        self.runtime.deliver(Observation::new(
            Kind::PaneForgotten,
            Subject::Pane(pane.id.clone()),
            self.now_ms(),
        ));
    }

    pub(crate) fn loaded(&self, plugin: &str) -> bool {
        self.runtime.status().iter().any(|status| {
            status.plugin.as_str() == plugin
                && matches!(status.health.as_str(), "ok" | "degraded" | "stopped")
        })
    }

    pub(crate) fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    pub(crate) fn pane(&mut self, callsign: &str) -> Pane {
        self.pane_like(Pane { callsign: callsign.to_string(), ..Pane::default() })
    }

    pub(crate) fn pane_like(&mut self, pane: Pane) -> Pane {
        let pane = Pane { id: format!("id-{}", pane.callsign), ..pane };
        self.host.recorded().world.panes.push(pane.clone());
        self.runtime.deliver(Observation::about(
            Kind::PaneOpened,
            &pane.project().unwrap(),
            self.now_ms(),
        ));
        pane
    }

    pub(crate) fn close(&mut self, pane: &Pane) {
        self.close_reporting(pane, true);
    }

    /// Closes a pane on a machine whose daemon reports its forgetting later, or is too old to.
    pub(crate) fn close_reporting(&mut self, pane: &Pane, forgetting: bool) {
        let closed = {
            let mut recorded = self.host.recorded();
            let index = recorded.world.panes.iter().position(|open| open.id == pane.id).unwrap();
            let closed = recorded.world.panes.remove(index).project().unwrap();
            recorded.world.closed.push(pane.id.clone());
            closed
        };
        let event = if closed.owned {
            muster_lua::pane_events::closed(&closed.record, true, self.now_ms(), None, None)
        } else {
            muster_lua::pane_events::linked_close(closed, self.now_ms(), None, None)
        };
        self.runtime.deliver(Observation { forgetting_unreported: !forgetting, ..event });
    }

    pub(crate) fn facts(&mut self, pane: &Pane, facts: Json) {
        let Json::Object(facts) = facts else { panic!("facts must be an object") };
        let (before, after) = {
            let mut recorded = self.host.recorded();
            let open = recorded.world.panes.iter_mut().find(|open| open.id == pane.id).unwrap();
            let before = open.project().unwrap();
            open.facts = facts;
            (before, open.project().unwrap())
        };
        let reported = muster_lua::pane_events::changed(
            &before.record,
            &after.record,
            after.owned,
            self.now_ms(),
        )
        .into_iter()
        .find(|event| event.kind == Kind::PaneFacts)
        .unwrap_or_else(|| {
            Observation::about(Kind::PaneFacts, &after, self.now_ms())
                .with("changed", serde_json::json!([]))
        });
        self.runtime.deliver(reported);
    }

    /// Ends a try as the daemon that acts on it would, and delivers its `intent.ended`.
    pub(crate) fn finish(&mut self, submission: u64, ending: muster_verbs::Ending) {
        let ended = {
            let mut recorded = self.host.recorded();
            recorded.now_ms = self.clock.now_ms();
            recorded.finish(submission, ending);
            recorded.completions.pop_front().expect("the try was in flight, and ended")
        };
        self.runtime.deliver(ended);
    }

    pub(crate) fn tell(&mut self, kind: Kind) {
        self.runtime.deliver(Observation::new(kind, Subject::None, self.now_ms()));
    }

    /// Moves the clock, running each timer when it comes due.
    pub(crate) fn advance(&mut self, by: Duration) {
        let mut remaining = by;
        for _ in 0..10_000 {
            match self.runtime.run_timers() {
                Some(wait) if wait <= remaining => {
                    self.clock.advance(wait);
                    remaining -= wait;
                }
                _ => break,
            }
        }
        self.clock.advance(remaining);
        self.runtime.run_timers();
    }

    /// The fields of every record with this event name.
    pub(crate) fn logged(&self, event: &str) -> Vec<BTreeMap<String, String>> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|record| record.event == event)
            .map(|record| record.fields.clone())
            .collect()
    }

    /// What plugins printed, in order.
    pub(crate) fn printed(&self) -> Vec<String> {
        self.logged("plugin.print").into_iter().map(|fields| fields["text"].clone()).collect()
    }

    pub(crate) fn status(&self, plugin: &str) -> PluginStatus {
        self.runtime
            .status()
            .into_iter()
            .rfind(|status| status.plugin.as_str() == plugin)
            .unwrap_or_else(|| panic!("no plugin `{plugin}`"))
    }

    /// The stored state of the one plugin of a name, as the JSON a daemon would write.
    pub(crate) fn stored(&mut self, plugin: &str) -> Json {
        self.runtime.flush();
        let mut saved = self.store.export();
        saved.retain(|(saved, _)| saved.name.as_str() == plugin);
        let [(_, file)] = saved.as_slice() else { panic!("{} of `{plugin}`", saved.len()) };
        serde_json::from_slice(file).unwrap()
    }
}
