//! What the runtime asks of the daemon (`muster_lua::host::Host`).

use std::sync::{Arc, Weak};

use muster_lua::host::{
    Busy, Holding, Host, Intent, Machine, OpKey, PluginId, Publication, Refused, World, caps,
};

use super::intents::{Intents, Subjected};
use crate::session::Shared;

pub(super) struct DaemonHost {
    pub(super) shared: Weak<Shared>,
    pub(super) machine: Machine,
    pub(super) intents: Arc<Intents>,
}

impl Host for DaemonHost {
    fn world(&self) -> World {
        let Some(shared) = self.shared.upgrade() else { return World::default() };
        // One lock at a time, each let go before the next is taken.
        let mut world = shared.lock().plugin_world(&self.machine.id);
        world.panes.extend(shared.api.linked.plugin_panes());
        world.groups = shared.messages().plugin_groups(&self.machine.id);
        // A member here has its participant's pane; one on another machine is found by its
        // callsign among the mirrored panes.
        for group in &mut world.groups {
            for member in group.members.iter_mut().filter(|member| member.pane.is_none()) {
                member.pane = world
                    .panes
                    .iter()
                    .find(|pane| pane.callsign == member.name)
                    .map(|pane| pane.id.clone());
            }
        }
        world.machine = self.machine.clone();
        world
    }

    fn holding(&self) -> Vec<Holding> {
        let Some(shared) = self.shared.upgrade() else { return Vec::new() };
        shared.messages().plugin_holdings()
    }

    fn busy(&self, _participant: &str) -> Busy {
        Busy::Unknown
    }

    /// Reads the subject pane's session and context under the session lock, lets it go, and
    /// queues.
    fn submit(&self, plugin: &PluginId, op: OpKey, intent: Intent) -> Result<u64, Refused> {
        let subjected = match (intent.pane(), self.shared.upgrade()) {
            (Some(pane), Some(shared)) => {
                let here = shared.lock().intent_subject(pane);
                here.or_else(|| {
                    let (mirrored, _) = shared.api.linked.pane(pane)?;
                    let session = (!mirrored.session.is_empty()).then_some(mirrored.session);
                    Some(Subjected { session, context: mirrored.context })
                })
                .unwrap_or_default()
            }
            _ => Subjected::default(),
        };
        self.intents.submit(plugin, op, intent, subjected)
    }

    fn retry(&self, plugin: &PluginId, id: u64) -> Result<(), Refused> {
        self.intents.retry(plugin, id)
    }

    /// Checks the caps. An event reaches the other plugins inside the runtime; records and
    /// decorations reach nothing outside it yet (section 20.1, steps 6 and 8).
    fn publish(&self, _plugin: &PluginId, publication: Publication) -> Result<(), Refused> {
        caps::check(&publication)
    }
}
