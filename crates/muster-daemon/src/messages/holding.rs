//! What each member of a group holds unread, as a plugin reads it in `muster.holding()` and hears
//! of in `msg.holding` (`docs/lua-plugins.md`, sections 9 and 11.2).
//!
//! Worked out on the doorbell's thread after its makers look, since whether a member's maker
//! will hear of it is that thread's to know, and only while a plugin runs: nothing else reads it.

use std::collections::BTreeMap;
use std::sync::Arc;

use muster_lua::host::{Closed, Holding, Kind, Observation, PromptRead, Subject, WakeState};
use muster_msg::{Presence, Ringable};

use super::Messages;
use super::doorbell::Held;
use super::makers::{self, Makers};
use super::presence::Panes;
use super::prompt::Unseen;
use crate::session::Shared;

/// Where a member's wake stands, as the doorbell left it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Waking {
    /// A wake for it is queued, rung and not yet taken, or handed to a command.
    pub(super) pending: bool,
    /// Of those, a ring typed into its prompt that it has not yet taken.
    pub(super) rung: bool,
    /// A ring for it the doorbell gave up on sits in its prompt, typed and not sent.
    pub(super) unsent: bool,
    /// What held the doorbell's last look to ring its pane, if anything did.
    pub(super) held: Option<Held>,
}

impl Waking {
    pub(super) fn of(messages: &Messages, holding: &muster_msg::Holding) -> Waking {
        let (name, group) = (&holding.name, &holding.group);
        Waking {
            pending: messages.wakes_for(name, group),
            rung: messages.rung.iter().any(|rung| rung.is_for(name, group)),
            unsent: messages
                .left
                .get(&holding.pane)
                .is_some_and(|left| left.is_ring_for(name, group)),
            held: messages.held.get(&holding.pane).cloned(),
        }
    }

    fn state(&self) -> WakeState {
        if self.unsent {
            WakeState::Unsent
        } else if self.rung {
            WakeState::Rung
        } else if self.pending && self.held.is_some() {
            WakeState::Held
        } else if self.pending {
            WakeState::Pending
        } else {
            WakeState::None
        }
    }
}

/// What this daemon's members hold, as the plugins were last told.
#[derive(Debug, Default)]
pub(super) struct Holdings {
    here: BTreeMap<(String, String), Holding>,
}

impl Holdings {
    /// Takes `now` as what is held, and answers each (group, member) whose entry changed, with
    /// its entry or nothing for one that no longer holds anything.
    fn replace(&mut self, now: Vec<Holding>) -> Vec<(String, String, Option<Holding>)> {
        let mut now: BTreeMap<(String, String), Holding> = now
            .into_iter()
            .map(|holding| ((holding.group.clone(), holding.member.clone()), holding))
            .collect();
        let mut changed = Vec::new();
        for (key, before) in &self.here {
            match now.get(key) {
                Some(after) if after == before => {}
                after => changed.push((key.0.clone(), key.1.clone(), after.cloned())),
            }
        }
        for (key, after) in &now {
            if !self.here.contains_key(key) {
                changed.push((key.0.clone(), key.1.clone(), Some(after.clone())));
            }
        }
        std::mem::swap(&mut self.here, &mut now);
        changed
    }

    pub(super) fn entries(&self) -> Vec<Holding> {
        self.here.values().cloned().collect()
    }
}

/// Every member of a group this daemon holds a pane for, and what it holds unread.
fn here(messages: &Messages, panes: &Panes, makers: &Makers) -> Vec<Holding> {
    super::stalls::holding_members(messages, panes)
        .into_iter()
        .map(|holding| {
            let waking = Waking::of(messages, &holding);
            let wake = waking.state();
            let doorbell = panes.doorbell(&holding.pane);
            let prompt = match (&waking.held, doorbell) {
                (Some(Held::Unseen(Unseen::Covered(_), _)), _) => PromptRead::Covered,
                (Some(Held::Unseen(Unseen::NoManifests | Unseen::Unreadable, _)), _)
                | (_, Ringable::NoPrompt) => PromptRead::Unreadable,
                _ => PromptRead::Empty,
            };
            let closed = messages
                .service
                .participant(&holding.name)
                .and_then(|participant| participant.pane_closed())
                .filter(|_| !panes.exists(&holding.pane))
                .map(|closed| Closed { by: closed.by.join(", "), at_ms: closed.at_ms });
            Holding {
                maker_will_hear: !makers::tells(&messages.service, panes, makers, &holding.pane)
                    .is_empty(),
                held_reason: match (&waking.held, wake) {
                    (Some(held), WakeState::Held) => Some(held.why().into_owned()),
                    _ => None,
                },
                can_ring: matches!(doorbell, Ringable::Rings | Ringable::AgentToCome),
                member: holding.name,
                pane: Some(holding.pane),
                group: holding.group,
                first: holding.first,
                first_at_ms: holding.first_at_ms,
                authors: holding.authors,
                woken: holding.woken,
                wake,
                prompt,
                closed,
                stale: false,
            }
        })
        .collect()
}

/// Works out what each member holds while a plugin runs, and tells the plugins each change.
pub(super) fn look(shared: &Arc<Shared>, makers: &Makers) {
    if !shared.plugins.any_running() {
        let mut messages = shared.messages();
        messages.holdings = Holdings::default();
        return;
    }
    let panes = Panes::of(shared);
    let mut messages = shared.messages();
    if messages.handing_over {
        return;
    }
    let now = here(&messages, &panes, makers);
    let changed = messages.holdings.replace(now);
    let Some(observer) = &messages.plugins else { return };
    for (group, member, holding) in changed {
        let owned = messages.service.home_of(&group).is_none();
        let holding = match holding {
            Some(holding) => serde_json::to_value(holding).unwrap_or_default(),
            None => serde_json::Value::Null,
        };
        let mut observation = Observation::new(
            Kind::MsgHolding,
            Subject::Group(group.clone()),
            crate::state_since::now_ms(),
        )
        .with("group", group)
        .with("member", member)
        .with("holding", holding);
        observation.owned = owned;
        observer.push(observation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(member: &str, first: u64) -> Holding {
        Holding { member: member.to_string(), group: "g".to_string(), first, ..Holding::default() }
    }

    #[test]
    fn a_replacement_answers_what_began_changed_and_ended() {
        let mut holdings = Holdings::default();
        let began = holdings.replace(vec![held("a", 1), held("b", 1)]);
        assert_eq!(began.len(), 2);
        assert!(holdings.replace(vec![held("a", 1), held("b", 1)]).is_empty(), "nothing moved");

        let changed = holdings.replace(vec![held("a", 2)]);
        assert_eq!(
            changed,
            [
                ("g".to_string(), "a".to_string(), Some(held("a", 2))),
                ("g".to_string(), "b".to_string(), None),
            ]
        );
        assert_eq!(holdings.entries(), [held("a", 2)]);
    }

    #[test]
    fn a_wake_reads_as_the_furthest_it_got() {
        let waking = |pending, rung, unsent, held| Waking { pending, rung, unsent, held };
        assert_eq!(waking(false, false, false, None).state(), WakeState::None);
        assert_eq!(waking(true, false, false, None).state(), WakeState::Pending);
        assert_eq!(waking(true, false, false, Some(Held::Draft)).state(), WakeState::Held);
        assert_eq!(waking(false, false, false, Some(Held::Draft)).state(), WakeState::None);
        assert_eq!(waking(true, true, false, None).state(), WakeState::Rung);
        assert_eq!(waking(true, true, true, None).state(), WakeState::Unsent);
    }
}
