//! What the runtime asks of the daemon (`muster_lua::host::Host`).

use std::sync::{Arc, Mutex, Weak};

use muster_core::diagnostics::poison;

use muster_lua::host::{
    Bound, Busy, Called, Clock, Holding, Host, Intent, Machine, PluginId, Publication, RecordPane,
    Refused, World,
};

use crate::session::Shared;
use crate::verbs::Verbs;

pub(super) struct DaemonHost {
    pub(super) shared: Weak<Shared>,
    pub(super) machine: Machine,
    pub(super) verbs: Arc<Verbs>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) cause: Arc<Mutex<Option<crate::api::Cause>>>,
}

impl Host for DaemonHost {
    fn world(&self) -> World {
        let Some(shared) = self.shared.upgrade() else { return World::default() };
        // One lock at a time, each let go before the next is taken.
        let mut world = shared.lock().plugin_world(&self.machine.id);
        world.panes.extend(shared.api.linked.plugin_panes());
        {
            let messages = shared.messages();
            world.groups = messages.plugin_groups(&self.machine.id);
            messages.helper_facts.apply(&mut world);
        }
        // A member here has its participant's pane. A member elsewhere may be named for its
        // pane, so look for that id or callsign on the member's link.
        for group in &mut world.groups {
            for member in group.members.iter_mut().filter(|member| member.pane.is_none()) {
                let qualified = muster_msg::split_machine(&member.name);
                member.pane = world
                    .panes
                    .iter()
                    .find(|pane| match qualified {
                        Some((name, machine)) => {
                            !pane.owned
                                && pane.machine == machine
                                && (pane.id == name || pane.callsign == name)
                        }
                        None => pane.owned && pane.callsign == member.name,
                    })
                    .map(|pane| pane.id.clone());
            }
        }
        world.machine = self.machine.clone();
        world
    }

    fn holding(&self) -> Vec<Holding> {
        let Some(shared) = self.shared.upgrade() else { return Vec::new() };
        crate::messages::plugin_holdings(&shared)
    }

    fn busy(&self, participant: &str) -> Busy {
        self.shared
            .upgrade()
            .map_or(Busy::Unknown, |shared| crate::messages::plugin_busy(&shared, participant))
    }

    fn call(&self, plugin: &PluginId, operation: &str, intent: Intent) -> Called {
        self.verbs.call(plugin, operation, intent)
    }

    fn cancel(&self, plugin: &PluginId, operation: &str) {
        self.verbs.cancel(plugin, operation);
    }

    fn read(&self, plugin: &PluginId, operation: &str) -> Option<Bound> {
        self.verbs.read(plugin, operation)
    }

    fn forget(&self, plugin: &PluginId, operation: &str) {
        self.verbs.forget(plugin, operation);
    }

    fn publish(&self, plugin: &PluginId, publication: Publication) -> Result<(), Refused> {
        if let Publication::Decoration { pane, key, decoration } = publication {
            let shared = self.shared.upgrade().ok_or_else(|| Refused::because("unavailable"))?;
            let cause = poison::lock(&self.cause, "daemon.plugin.decoration_cause").clone();
            return shared.lock().set_plugin_decoration(plugin, &pane, key, decoration, cause);
        }
        self.publish_record_or_event(plugin, publication, false)
    }

    fn restore_record(&self, plugin: &PluginId, record: Publication) -> Result<(), Refused> {
        self.publish_record_or_event(plugin, record, true)
    }

    fn remove_plugin_records(&self, plugin: &PluginId) {
        if let Some(shared) = self.shared.upgrade() {
            shared.api.remove_plugin_records(plugin, self.clock.now_ms());
            shared.lock().remove_plugin_decorations(plugin.as_str());
        }
    }

    fn set_plugin_order(&self, plugins: &[PluginId]) {
        if let Some(shared) = self.shared.upgrade() {
            shared.lock().set_plugin_order(plugins.iter().map(ToString::to_string).collect());
        }
    }

    fn pane_records(&self, pane: &str, state: RecordPane) {
        if let Some(shared) = self.shared.upgrade() {
            shared.api.plugin_pane_records(pane, state, self.clock.now_ms());
        }
    }

    fn reconcile_records(&self, world: &World) {
        if let Some(shared) = self.shared.upgrade() {
            shared.api.reconcile_plugin_records(world, self.clock.now_ms());
        }
    }
}

impl DaemonHost {
    fn publish_record_or_event(
        &self,
        plugin: &PluginId,
        publication: Publication,
        restore: bool,
    ) -> Result<(), Refused> {
        let shared = self.shared.upgrade().ok_or_else(|| Refused::because("unavailable"))?;
        let visible = match &publication {
            Publication::Record { pane: Some(pane), value: Some(_), durable, .. } => {
                let session = shared.lock();
                if session.runs(pane) {
                    true
                } else if *durable
                    && (session.reopen_until(pane).is_some() || (restore && session.restoring()))
                {
                    false
                } else if restore {
                    return Ok(());
                } else {
                    return Err(Refused::because("no_pane"));
                }
            }
            _ => true,
        };
        let cause = poison::lock(&self.cause, "daemon.plugin.action_cause").clone();
        shared.api.plugin_publication(
            plugin,
            publication,
            self.clock.as_ref(),
            restore,
            visible,
            cause.as_ref(),
        )
    }
}
