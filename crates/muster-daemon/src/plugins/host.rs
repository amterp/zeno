//! What the runtime asks of the daemon (`muster_lua::host::Host`).
//!
//! Intents are refused here until the threads that carry them out exist
//! (`docs/lua-plugins.md`, section 20.1, step 3), with the word `unsupported`, which a plugin
//! reads as the reason its call returned nil.

use std::sync::Weak;

use muster_lua::host::{
    Busy, Holding, Host, Intent, Machine, OpKey, PluginId, Publication, Refused, World, caps,
};

use crate::session::Shared;

pub(super) struct DaemonHost {
    pub(super) shared: Weak<Shared>,
    pub(super) machine: Machine,
}

impl Host for DaemonHost {
    fn world(&self) -> World {
        let Some(shared) = self.shared.upgrade() else { return World::default() };
        // One lock at a time, each let go before the next is taken.
        let mut world = shared.lock().plugin_world(&self.machine.id);
        world.groups = shared.messages().plugin_groups(&self.machine.id);
        for group in &mut world.groups {
            for member in &mut group.members {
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
        Vec::new()
    }

    fn busy(&self, _participant: &str) -> Busy {
        Busy::Unknown
    }

    fn submit(&self, _plugin: &PluginId, _op: OpKey, _intent: Intent) -> Result<(), Refused> {
        Err(Refused::because("unsupported"))
    }

    fn retry(&self, _plugin: &PluginId, _id: u64) -> Result<(), Refused> {
        Err(Refused::because("unsupported"))
    }

    /// Checks the caps. An event reaches the other plugins inside the runtime; records and
    /// decorations reach nothing outside it yet (section 20.1, steps 6 and 8).
    fn publish(&self, _plugin: &PluginId, publication: Publication) -> Result<(), Refused> {
        caps::check(&publication)
    }
}
