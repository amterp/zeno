//! The publishing daemon's overlays: who owns each key, which generation is live, and what a
//! response or submission may still reach.
//!
//! A key belongs to an [`Identity`], a plugin or a client connection, at one epoch: the plugin's
//! load generation, or the connection's. A newer epoch retires every overlay of the older one,
//! and an older epoch can no longer publish. Each accepted publication gets a new generation,
//! never reused, and an unguessable [`Handle`] that lets a program the publisher trusts press its
//! buttons. A card that takes an answer holds its key for its whole generation, so acceptance is
//! decided here, without asking any window whether somebody is typing. Removal always wins.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::{self, Write as _};

use flexid::RandomSource;

use super::feedback::{EndReason, Feedback, Origin, Signal};
use super::spec::OverlaySpec;
use super::validate::{Limits, Rejection, RejectionCode, validate_key};

const HANDLE_BYTES: usize = 16;
const RATE_WINDOW_MS: u64 = 1000;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Identity {
    /// A plugin by name and where it came from (`builtin`, `local`, `user`, `package:...`).
    Plugin { name: String, source: String },
    /// A CLI or API client's publishing connection.
    Connection { id: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub identity: Identity,
    pub epoch: u64,
}

/// The capability to answer an overlay's buttons as a script. Only its publisher gets it.
#[derive(Clone, PartialEq, Eq)]
pub struct Handle(String);

impl Handle {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn mint(random: &mut impl RandomSource) -> Result<Handle, Rejection> {
        let mut bytes = [0u8; HANDLE_BYTES];
        random.fill_bytes(&mut bytes).map_err(|error| {
            Rejection::new(RejectionCode::Limit, format!("no randomness for a handle: {error}"))
        })?;
        let mut hex = String::with_capacity(HANDLE_BYTES * 2);
        for byte in bytes {
            let _ = write!(hex, "{byte:02x}");
        }
        Ok(Handle(hex))
    }

    /// Compares without stopping at the first difference.
    fn matches(&self, presented: &str) -> bool {
        self.0.len() == presented.len()
            && self.0.bytes().zip(presented.bytes()).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
    }
}

impl fmt::Debug for Handle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Handle(..)")
    }
}

#[derive(Debug)]
pub struct Accepted {
    pub generation: u64,
    pub handle: Handle,
    /// Overlays this publication ended: the key's previous generation, and every overlay of an
    /// older epoch of the same identity.
    pub ended: Vec<Ended>,
}

/// A generation that ended. Its feedback goes to the publisher only while that publisher lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub identity: Identity,
    pub key: String,
    pub generation: u64,
    pub reason: EndReason,
}

impl Ended {
    pub fn feedback(&self) -> Feedback {
        Feedback {
            key: self.key.clone(),
            generation: self.generation,
            signal: Signal::Ended { reason: self.reason },
        }
    }
}

/// What a person sent from a card: a choice, a note, or both, under an id the host minted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submission {
    pub id: String,
    pub choice: Option<String>,
    pub text: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Responded {
    Delivered(Feedback),
    /// The response id was used before for this generation; nothing new is delivered.
    AlreadySo,
}

#[derive(Debug)]
struct Live {
    epoch: u64,
    generation: u64,
    handle: Handle,
    spec: OverlaySpec,
    expires_at_ms: Option<u64>,
    submissions: BTreeMap<String, (Option<String>, Option<String>)>,
    responses: BTreeSet<String>,
}

#[derive(Debug, Default)]
struct Rate {
    window_start_ms: u64,
    count: u32,
}

#[derive(Debug, Default)]
pub struct Ledger {
    last_generation: u64,
    epochs: HashMap<Identity, u64>,
    live: BTreeMap<(Identity, String), Live>,
    keys: HashMap<u64, (Identity, String)>,
    rates: HashMap<Identity, Rate>,
}

impl Ledger {
    pub fn new() -> Ledger {
        Ledger::default()
    }

    /// Publishes or atomically replaces `owner`'s overlay at `key`. A refusal leaves the
    /// previous version in place.
    pub fn put(
        &mut self,
        owner: &Owner,
        key: &str,
        spec: OverlaySpec,
        now_ms: u64,
        limits: &Limits,
        random: &mut impl RandomSource,
    ) -> Result<Accepted, Rejection> {
        validate_key(key)?;
        let known = self.epochs.get(&owner.identity).copied();
        if known.is_some_and(|epoch| owner.epoch < epoch) {
            return Err(Rejection::new(
                RejectionCode::Stale,
                "a newer load or connection of this publisher has replaced this one",
            ));
        }
        let slot = (owner.identity.clone(), key.to_string());
        let newer_epoch = known.is_some_and(|epoch| owner.epoch > epoch);
        if !newer_epoch && self.live.get(&slot).is_some_and(|live| live.spec.is_interactive()) {
            return Err(Rejection::new(
                RejectionCode::Busy,
                format!("{key} is taking an answer until it is removed, dismissed or ends"),
            ));
        }
        let held = if newer_epoch { 0 } else { self.count(&owner.identity) };
        let replacing = !newer_epoch && self.live.contains_key(&slot);
        if !replacing && held >= limits.max_overlays_per_publisher {
            return Err(Rejection::new(
                RejectionCode::Limit,
                format!("a publisher holds at most {} overlays", limits.max_overlays_per_publisher),
            ));
        }
        let rate = self.rates.entry(owner.identity.clone()).or_default();
        if now_ms.saturating_sub(rate.window_start_ms) >= RATE_WINDOW_MS || rate.count == 0 {
            *rate = Rate { window_start_ms: now_ms, count: 0 };
        }
        if rate.count >= limits.max_updates_per_second {
            return Err(Rejection::new(
                RejectionCode::Limit,
                format!(
                    "a publisher updates at most {} times a second",
                    limits.max_updates_per_second
                ),
            ));
        }
        let handle = Handle::mint(random)?;
        rate.count += 1;

        let mut ended = Vec::new();
        if newer_epoch {
            ended = self.retire(&owner.identity);
        } else if let Some(previous) = self.take(&slot) {
            ended.push(Ended {
                identity: owner.identity.clone(),
                key: key.to_string(),
                generation: previous.generation,
                reason: EndReason::Replaced,
            });
        }
        self.epochs.insert(owner.identity.clone(), owner.epoch);
        self.last_generation += 1;
        let generation = self.last_generation;
        let expires_at_ms = spec.ttl_ms.map(|ttl_ms| now_ms.saturating_add(ttl_ms));
        self.keys.insert(generation, slot.clone());
        self.live.insert(
            slot,
            Live {
                epoch: owner.epoch,
                generation,
                handle: handle.clone(),
                spec,
                expires_at_ms,
                submissions: BTreeMap::new(),
                responses: BTreeSet::new(),
            },
        );
        Ok(Accepted { generation, handle, ended })
    }

    /// Withdraws `owner`'s overlay at `key`. Idempotent; a stale owner removes nothing.
    pub fn remove(&mut self, owner: &Owner, key: &str) -> Option<Ended> {
        let slot = (owner.identity.clone(), key.to_string());
        if self.live.get(&slot)?.epoch != owner.epoch {
            return None;
        }
        self.end_slot(&slot, EndReason::Removed)
    }

    /// Ends every overlay of `identity`: it stopped, reloaded, was disabled or handed off.
    pub fn retire(&mut self, identity: &Identity) -> Vec<Ended> {
        let slots: Vec<_> =
            self.live.keys().filter(|(owner, _)| owner == identity).cloned().collect();
        slots.iter().filter_map(|slot| self.end_slot(slot, EndReason::Removed)).collect()
    }

    /// Ends a live generation for a reason only the host knows: its target or window went away,
    /// or no window may answer it.
    pub fn end(&mut self, generation: u64, reason: EndReason) -> Option<Ended> {
        let slot = self.keys.get(&generation)?.clone();
        self.end_slot(&slot, reason)
    }

    /// Ends every overlay whose `ttl_ms` ran out by `now_ms`.
    pub fn expire(&mut self, now_ms: u64) -> Vec<Ended> {
        let due: Vec<_> = self
            .live
            .iter()
            .filter(|(_, live)| live.expires_at_ms.is_some_and(|at| at <= now_ms))
            .map(|(slot, _)| slot.clone())
            .collect();
        due.iter().filter_map(|slot| self.end_slot(slot, EndReason::Expired)).collect()
    }

    /// The person closed the card.
    pub fn dismiss(&mut self, generation: u64) -> Option<Feedback> {
        let slot = self.keys.get(&generation)?.clone();
        let live = self.take(&slot)?;
        Some(Feedback { key: slot.1, generation: live.generation, signal: Signal::Dismissed })
    }

    /// A person pressed one of the card's buttons at a window.
    pub fn press(&mut self, generation: u64, button: &str) -> Result<Feedback, Rejection> {
        let (key, live) = self.live_mut(generation)?;
        has_button(&live.spec, button)?;
        Ok(Feedback {
            key,
            generation,
            signal: Signal::Button { button: button.to_string(), origin: Origin::Window },
        })
    }

    /// A program holding the publisher's handle pressed a button. Each `response` id is
    /// delivered once per generation.
    pub fn respond(
        &mut self,
        handle: &str,
        generation: u64,
        button: &str,
        response: &str,
    ) -> Result<Responded, Rejection> {
        let (key, live) = self.live_mut(generation)?;
        if !live.handle.matches(handle) {
            return Err(gone());
        }
        has_button(&live.spec, button)?;
        if response.is_empty() {
            return Err(Rejection::new(RejectionCode::Invalid, "a response needs an id"));
        }
        if !live.responses.insert(response.to_string()) {
            return Ok(Responded::AlreadySo);
        }
        Ok(Responded::Delivered(Feedback {
            key,
            generation,
            signal: Signal::Button { button: button.to_string(), origin: Origin::Script },
        }))
    }

    /// A person submitted from the card. An explicit retry of the same payload reuses its id
    /// and is delivered again, for the publisher to deduplicate; the same id with different
    /// content is refused, since edited content gets a new id.
    pub fn submit(
        &mut self,
        generation: u64,
        submission: Submission,
    ) -> Result<Feedback, Rejection> {
        let (key, live) = self.live_mut(generation)?;
        let card =
            live.spec.card.as_ref().filter(|card| card.is_interactive()).ok_or_else(|| {
                Rejection::new(RejectionCode::Invalid, "the card takes no answer")
            })?;
        if submission.id.is_empty() {
            return Err(Rejection::new(RejectionCode::Invalid, "a submission needs an id"));
        }
        if let Some(choice) = &submission.choice
            && !card.choices.iter().any(|offered| &offered.id == choice)
        {
            return Err(Rejection::new(RejectionCode::Invalid, "the card offers no such choice"));
        }
        let text = submission.text.filter(|text| !text.trim().is_empty());
        if text.is_some() && card.composer.is_none() {
            return Err(Rejection::new(RejectionCode::Invalid, "the card has no composer"));
        }
        if submission.choice.is_none() && text.is_none() {
            return Err(Rejection::new(
                RejectionCode::Invalid,
                "a submission carries a choice, a nonblank note, or both",
            ));
        }
        let payload = (submission.choice.clone(), text.clone());
        match live.submissions.get(&submission.id) {
            Some(sent) if *sent != payload => {
                return Err(Rejection::new(
                    RejectionCode::Invalid,
                    "that submission id was sent with other content; edited content takes a new id",
                ));
            }
            Some(_) => {}
            None => {
                live.submissions.insert(submission.id.clone(), payload);
            }
        }
        Ok(Feedback {
            key,
            generation,
            signal: Signal::Submitted {
                submission: submission.id,
                choice: submission.choice,
                text,
            },
        })
    }

    /// The live generation at `owner`'s `key`.
    pub fn generation(&self, identity: &Identity, key: &str) -> Option<u64> {
        self.live.get(&(identity.clone(), key.to_string())).map(|live| live.generation)
    }

    pub fn spec(&self, generation: u64) -> Option<&OverlaySpec> {
        let slot = self.keys.get(&generation)?;
        self.live.get(slot).map(|live| &live.spec)
    }

    fn count(&self, identity: &Identity) -> usize {
        self.live.keys().filter(|(owner, _)| owner == identity).count()
    }

    fn take(&mut self, slot: &(Identity, String)) -> Option<Live> {
        let live = self.live.remove(slot)?;
        self.keys.remove(&live.generation);
        Some(live)
    }

    fn end_slot(&mut self, slot: &(Identity, String), reason: EndReason) -> Option<Ended> {
        let live = self.take(slot)?;
        Some(Ended {
            identity: slot.0.clone(),
            key: slot.1.clone(),
            generation: live.generation,
            reason,
        })
    }

    fn live_mut(&mut self, generation: u64) -> Result<(String, &mut Live), Rejection> {
        let slot = self.keys.get(&generation).ok_or_else(gone)?;
        let key = slot.1.clone();
        let live = self.live.get_mut(slot).ok_or_else(gone)?;
        Ok((key, live))
    }
}

/// The same refusal for an unknown generation and a wrong handle, so neither can be probed.
fn gone() -> Rejection {
    Rejection::new(RejectionCode::Stale, "no live overlay answers to that handle and generation")
}

fn has_button(spec: &OverlaySpec, button: &str) -> Result<(), Rejection> {
    let offered =
        spec.card.as_ref().is_some_and(|card| card.actions.iter().any(|b| b.id == button));
    if offered {
        Ok(())
    } else {
        Err(Rejection::new(RejectionCode::Invalid, format!("the card has no button {button:?}")))
    }
}

#[cfg(test)]
mod tests;
