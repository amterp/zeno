//! The one copy of the workspace every plugin reads (`docs/contracts.md`, section 5.3).
//!
//! It is made in three parts, one for each lock the workspace lives behind, and a part is made
//! again only after something behind its lock may have changed. A plugin that reads the workspace
//! when nothing has changed takes none of those locks.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use zeno_core::diagnostics::poison;
use zeno_lua::host::{Machine, MachineStatus, World};

use crate::clock;
use crate::messages::peer::Link;
use crate::session::{OwnWorkspace, Shared};

#[derive(Debug, Default)]
pub(crate) struct SharedCopy {
    kept: Mutex<Kept>,
    /// How many parts have been made since the daemon began.
    parts_made: AtomicU64,
}

#[derive(Debug, Default)]
struct Kept {
    own: Option<Own>,
    messages: Option<Messages>,
    linked: Option<Linked>,
    whole: Option<Arc<World>>,
}

/// This daemon's panes, closed panes and windows.
#[derive(Debug)]
struct Own {
    session_changes: u64,
    /// Each link whose tabs are drawn in, by its number, and how often its tabs had changed.
    links: Vec<(u64, u64)>,
    part: OwnWorkspace,
}

/// The groups this daemon keeps or holds a copy of, and what their members hold unread.
#[derive(Debug)]
struct Messages {
    own_changes: u64,
    /// The groups' participants are placed by what the linked machines said of them.
    linked_changes: u64,
    part: World,
}

/// What the linked machines last said of their panes and groups.
#[derive(Debug)]
struct Linked {
    linked_changes: u64,
    part: World,
}

impl Own {
    fn make(shared: &Shared, machine: &Machine, links: &[Arc<Link>]) -> Own {
        // Counted before the tabs are read, so a tab that changes meanwhile has the part made again.
        let counted = counted(links);
        let session = shared.lock();
        Own {
            session_changes: session.changes(),
            links: counted,
            part: session.plugin_workspace(&shared.api.source(), &machine.name, links),
        }
    }

    fn is_current(&self, shared: &Shared, links: &[Arc<Link>]) -> bool {
        self.session_changes == shared.session.changes()
            && self.links == counted(links)
            && self.part.is_current(clock::now_ms())
    }
}

fn counted(links: &[Arc<Link>]) -> Vec<(u64, u64)> {
    links.iter().map(|link| (link.number, link.tab_changes())).collect()
}

impl Messages {
    fn make(shared: &Shared) -> Messages {
        let linked_changes = shared.api.linked.changes();
        let messages = shared.messages();
        let mut part = World::default();
        messages.plugin_groups(&mut part);
        part.person.in_reach = messages.helper_facts.person_in_reach;
        part.workstation = messages.human_home_elsewhere();
        part.holdings = messages.plugin_holdings();
        Messages { own_changes: messages.changes(), linked_changes, part }
    }

    fn is_current(&self, shared: &Shared) -> bool {
        self.own_changes == shared.messages.changes()
            && self.linked_changes == shared.api.linked.changes()
    }
}

impl Linked {
    fn make(shared: &Shared) -> Linked {
        let (linked_changes, part) = shared.api.linked.plugin_world();
        Linked { linked_changes, part }
    }

    fn is_current(&self, shared: &Shared) -> bool {
        self.linked_changes == shared.api.linked.changes()
    }
}

impl SharedCopy {
    pub(crate) fn world(&self, shared: &Shared, machine: &Machine) -> Arc<World> {
        let mut kept = poison::lock(&self.kept, "daemon.plugin.workspace_copy");
        // Read under the lock, or a reader that waited for it would put back links that had changed.
        let links = shared.peers.speaking(zeno_daemon_proto::version::OLDEST_LINKED);
        let before = self.parts_made.load(Ordering::Relaxed);
        // One of the daemon's locks at a time, each let go before the next is taken.
        self.renew(
            &mut kept.own,
            |own| own.is_current(shared, &links),
            || Own::make(shared, machine, &links),
        );
        self.renew(&mut kept.messages, |part| part.is_current(shared), || Messages::make(shared));
        self.renew(&mut kept.linked, |part| part.is_current(shared), || Linked::make(shared));
        let unchanged = before == self.parts_made.load(Ordering::Relaxed);
        if unchanged && let Some(whole) = &kept.whole {
            let whole = Arc::clone(whole);
            if cfg!(debug_assertions) {
                kept.check(shared, machine);
            }
            return whole;
        }
        let whole = Arc::new(kept.join(machine));
        kept.whole = Some(Arc::clone(&whole));
        whole
    }

    fn renew<P>(&self, part: &mut Option<P>, current: impl Fn(&P) -> bool, make: impl Fn() -> P) {
        if !part.as_ref().is_some_and(current) {
            *part = Some(make());
            self.parts_made.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(crate) fn parts_made(&self) -> u64 {
        self.parts_made.load(Ordering::Relaxed)
    }
}

impl Kept {
    fn join(&self, machine: &Machine) -> World {
        let (Some(own), Some(messages), Some(linked)) = (&self.own, &self.messages, &self.linked)
        else {
            unreachable!("every part is made before they are joined");
        };
        let (own, messages, linked) = (&own.part, &messages.part, &linked.part);
        let mut world = World {
            machine: machine.clone(),
            panes: own.panes.iter().chain(&linked.panes).cloned().collect(),
            closed: own.closed.iter().chain(&linked.closed).cloned().collect(),
            workspace: own.workspace.clone(),
            workstation: if own.has_workspace { None } else { messages.workstation.clone() },
            ..messages.clone()
        };
        let held: HashSet<&str> =
            messages.groups.iter().map(|group| group.record.group.as_str()).collect();
        let elsewhere =
            linked.groups.iter().filter(|group| !held.contains(group.record.group.as_str()));
        world.groups.extend(elsewhere.cloned());
        for (plugin, holdings) in &linked.plugin_holdings {
            world.plugin_holdings.entry(plugin.clone()).or_default().extend(holdings.clone());
        }
        world.machines.push(MachineStatus {
            daemon: machine.daemon.clone(),
            name: machine.name.clone(),
            version: machine.version.clone(),
            state: "current".into(),
        });
        world.machines.extend(linked.machines.iter().cloned());
        super::workspace::attach_pane_floats(&mut world, &own.tab_floats);
        world
    }

    /// A change the counts missed would leave every plugin reading an old workspace, so a debug
    /// build makes each part again and compares.
    fn check(&self, shared: &Shared, machine: &Machine) {
        let links = shared.peers.speaking(zeno_daemon_proto::version::OLDEST_LINKED);
        if let Some(kept) = &self.own {
            let fresh = Own::make(shared, machine, &links);
            let missed = !fresh.part.reads_as(&kept.part) && kept.is_current(shared, &links);
            assert!(!missed, "a change to this daemon's panes was not counted");
        }
        if let Some(kept) = &self.messages {
            let fresh = Messages::make(shared);
            let missed = fresh.part != kept.part && kept.is_current(shared);
            assert!(!missed, "a change to the messages was not counted");
        }
        if let Some(kept) = &self.linked {
            let fresh = Linked::make(shared);
            let missed = fresh.part != kept.part && kept.is_current(shared);
            assert!(!missed, "a change to the linked machines was not counted");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::{mixed_tab, scratch};

    /// Each handler that read the workspace used to copy every pane, group and unread message, so
    /// a daemon with 150 groups spent minutes at a full core after a takeover.
    #[test]
    fn the_workspace_is_copied_again_only_where_it_may_have_changed() {
        let dir = scratch("shared-copy");
        let (shared, _events, _pid) = mixed_tab(&dir);
        let copy = SharedCopy::default();
        let machine = Machine::default();
        let read = || copy.world(&shared, &machine);

        let first = read();
        assert_eq!(first.panes.len(), 2);
        assert_eq!(copy.parts_made(), 3);
        let _ = shared.lock().home();
        assert!(Arc::ptr_eq(&first, &read()), "a read of the session had it copied again");
        assert_eq!(copy.parts_made(), 3);

        shared.lock().pane_io("terminal").unwrap().record_accepted_input(7);
        let typed = read();
        assert_eq!(typed.pane("terminal").unwrap().record.last_input_at_ms, Some(7));
        assert_eq!(copy.parts_made(), 4);

        shared.messages().helper_facts.person_in_reach = true;
        let reached = read();
        assert!(reached.person.in_reach && !typed.person.in_reach);
        assert_eq!(copy.parts_made(), 5);
        assert!(
            Arc::ptr_eq(&typed.panes[0], &reached.panes[0]),
            "a change to the messages had the panes copied again"
        );
    }
}
