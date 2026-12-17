//! The publishing daemon's overlays: who owns each key, which generation is live, and what a
//! response or submission may still reach.
//!
//! A key belongs to an [`Identity`], a plugin or a client connection, at one epoch: the plugin's
//! load generation, or the connection's. The host calls [`Ledger::begin`] when the plugin loads
//! or the connection opens, which ends every overlay of an older epoch, and [`Ledger::retire`]
//! when the plugin stops or the connection closes. Only the running epoch publishes: an older
//! one, or one that was retired, is refused `stale`, and retiring an epoch that is no longer
//! running ends nothing. A closed connection leaves nothing behind, and a plugin leaves only the
//! number of its last epoch.
//!
//! Each accepted publication gets a new generation, never reused, and an unguessable [`Handle`]
//! that lets a program the publisher trusts press its buttons. A card that takes an answer holds
//! its key for its whole generation, so acceptance is decided here, without asking any window
//! whether somebody is typing. Removal always wins. A submission stays pending until the
//! publisher acknowledges it; one still pending when its generation ends is uncertain.

use std::collections::{BTreeMap, HashMap};
use std::fmt::{self, Write as _};

use flexid::RandomSource;

use super::feedback::{Delivery, EndReason, Feedback, Origin, Receipt, Signal};
use super::spec::OverlaySpec;
use super::validate::{Limits, Rejection, RejectionCode, validate_key};

const HANDLE_BYTES: usize = 16;
const RATE_WINDOW_MS: u64 = 1000;

/// Response ids a generation remembers, so a repeated one is answered `already_so`.
pub const MAX_RESPONSES_PER_GENERATION: usize = 64;
/// Distinct submission ids a generation takes.
pub const MAX_SUBMISSIONS_PER_GENERATION: usize = 64;
/// A response or submission id, which its sender chooses.
pub const MAX_ANSWER_ID_BYTES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Identity {
    /// A plugin by name and where it came from (`builtin`, `local`, `user`, `package:...`).
    Plugin { name: String, source: String },
    /// A CLI or API client's publishing connection. A daemon never reuses a connection's id,
    /// which is what lets a closed one be forgotten.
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
    /// The key's previous generation, which this publication replaced.
    pub ended: Vec<Ended>,
}

/// A generation that ended. Its feedback goes to the publisher only while that publisher lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub identity: Identity,
    pub key: String,
    pub generation: u64,
    pub reason: EndReason,
    /// Submissions the publisher never acknowledged.
    pub unacknowledged: Vec<String>,
}

impl Ended {
    pub fn feedback(&self) -> Feedback {
        Feedback {
            key: self.key.clone(),
            generation: self.generation,
            signal: Signal::Ended { reason: self.reason },
        }
    }

    /// What the window that sent each unacknowledged submission hears: it may have arrived.
    pub fn receipts(&self) -> Vec<Receipt> {
        uncertain(self.generation, &self.unacknowledged)
    }
}

/// A card the person closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dismissed {
    pub feedback: Feedback,
    pub receipts: Vec<Receipt>,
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
    /// The response id was used before for this generation and the same button; nothing new
    /// is delivered.
    AlreadySo,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Acknowledged {
    /// The final receipt, for the window that sent the submission.
    Receipt(Receipt),
    /// The submission was acknowledged before with the same outcome.
    AlreadySo,
}

#[derive(Debug)]
struct Live {
    epoch: u64,
    generation: u64,
    handle: Handle,
    spec: OverlaySpec,
    expires_at_ms: Option<u64>,
    submissions: BTreeMap<String, Sent>,
    /// Each response id, and the button it pressed.
    responses: BTreeMap<String, String>,
}

#[derive(Debug)]
struct Sent {
    choice: Option<String>,
    text: Option<String>,
    delivery: Delivery,
}

#[derive(Debug)]
struct Publisher {
    epoch: u64,
    running: bool,
    rate: Rate,
}

#[derive(Debug, Default)]
struct Rate {
    window_start_ms: u64,
    count: u32,
}

#[derive(Debug, Default)]
pub struct Ledger {
    last_generation: u64,
    publishers: HashMap<Identity, Publisher>,
    live: BTreeMap<(Identity, String), Live>,
    keys: HashMap<u64, (Identity, String)>,
}

impl Ledger {
    pub fn new() -> Ledger {
        Ledger::default()
    }

    /// Starts `owner`'s epoch: a plugin loaded or a connection opened. Ends every overlay of an
    /// older epoch of the same identity. Beginning the running epoch again changes nothing; an
    /// older epoch, or one already retired, is refused.
    pub fn begin(&mut self, owner: &Owner) -> Result<Vec<Ended>, Rejection> {
        let ended = match self.publishers.get(&owner.identity) {
            Some(known)
                if owner.epoch < known.epoch || (owner.epoch == known.epoch && !known.running) =>
            {
                return Err(superseded());
            }
            Some(known) if owner.epoch == known.epoch => return Ok(Vec::new()),
            Some(_) => self.end_identity(&owner.identity),
            None => Vec::new(),
        };
        self.publishers.insert(
            owner.identity.clone(),
            Publisher { epoch: owner.epoch, running: true, rate: Rate::default() },
        );
        Ok(ended)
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
        if !self.is_running(owner) {
            return Err(superseded());
        }
        let slot = (owner.identity.clone(), key.to_string());
        if self.live.get(&slot).is_some_and(|live| live.spec.is_interactive()) {
            return Err(Rejection::new(
                RejectionCode::Busy,
                format!("{key} is taking an answer until it is removed, dismissed or ends"),
            ));
        }
        let replacing = self.live.contains_key(&slot);
        if !replacing && self.count(&owner.identity) >= limits.max_overlays_per_publisher {
            return Err(Rejection::new(
                RejectionCode::Limit,
                format!("a publisher holds at most {} overlays", limits.max_overlays_per_publisher),
            ));
        }
        let rate = &mut self.publishers.get_mut(&owner.identity).ok_or_else(superseded)?.rate;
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

        let ended: Vec<Ended> = self.end_slot(&slot, EndReason::Replaced).into_iter().collect();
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
                responses: BTreeMap::new(),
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

    /// Ends `owner`'s epoch and every overlay it holds: the plugin stopped, was disabled or
    /// handed off, or the connection closed. A late call for an epoch that is no longer running
    /// ends nothing, so it cannot clear a newer load's overlays.
    pub fn retire(&mut self, owner: &Owner) -> Vec<Ended> {
        if !self.is_running(owner) {
            return Vec::new();
        }
        let ended = self.end_identity(&owner.identity);
        match owner.identity {
            Identity::Connection { .. } => {
                self.publishers.remove(&owner.identity);
            }
            Identity::Plugin { .. } => {
                if let Some(publisher) = self.publishers.get_mut(&owner.identity) {
                    *publisher =
                        Publisher { epoch: owner.epoch, running: false, rate: Rate::default() };
                }
            }
        }
        ended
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
    pub fn dismiss(&mut self, generation: u64) -> Option<Dismissed> {
        let slot = self.keys.get(&generation)?.clone();
        let live = self.take(&slot)?;
        Some(Dismissed {
            feedback: Feedback { key: slot.1, generation, signal: Signal::Dismissed },
            receipts: uncertain(generation, &unacknowledged(&live)),
        })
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
    /// delivered once per generation, and stays bound to the button it pressed.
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
        answer_id("response", response)?;
        match live.responses.get(response) {
            Some(pressed) if pressed == button => return Ok(Responded::AlreadySo),
            Some(_) => {
                return Err(Rejection::new(
                    RejectionCode::Invalid,
                    "that response id pressed another button; a new response takes a new id",
                ));
            }
            None if live.responses.len() >= MAX_RESPONSES_PER_GENERATION => {
                return Err(Rejection::new(
                    RejectionCode::Limit,
                    format!(
                        "an overlay takes at most {MAX_RESPONSES_PER_GENERATION} responses; \
                         publish it again for more"
                    ),
                ));
            }
            None => {
                live.responses.insert(response.to_string(), button.to_string());
            }
        }
        Ok(Responded::Delivered(Feedback {
            key,
            generation,
            signal: Signal::Button { button: button.to_string(), origin: Origin::Script },
        }))
    }

    /// A person submitted from the card. It is pending until the publisher acknowledges it.
    /// An explicit retry of the same payload reuses its id and is delivered again, pending
    /// again, for the publisher to deduplicate; the same id with different content is refused,
    /// since edited content gets a new id.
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
        answer_id("submission", &submission.id)?;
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
        let full = live.submissions.len() >= MAX_SUBMISSIONS_PER_GENERATION;
        match live.submissions.get_mut(&submission.id) {
            Some(sent) if sent.choice != submission.choice || sent.text != text => {
                return Err(Rejection::new(
                    RejectionCode::Invalid,
                    "that submission id was sent with other content; edited content takes a new id",
                ));
            }
            Some(sent) => sent.delivery = Delivery::Pending,
            None if full => {
                return Err(Rejection::new(
                    RejectionCode::Limit,
                    format!(
                        "an overlay takes at most {MAX_SUBMISSIONS_PER_GENERATION} submissions"
                    ),
                ));
            }
            None => {
                live.submissions.insert(
                    submission.id.clone(),
                    Sent {
                        choice: submission.choice.clone(),
                        text: text.clone(),
                        delivery: Delivery::Pending,
                    },
                );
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

    /// `owner` received a submission, or refused it with a reason the person reads. Only the
    /// publisher acknowledges: a Lua plugin's host once its handler returns, a CLI or API
    /// publisher explicitly.
    pub fn acknowledge(
        &mut self,
        owner: &Owner,
        generation: u64,
        submission: &str,
        refusal: Option<String>,
    ) -> Result<Acknowledged, Rejection> {
        let slot = self.keys.get(&generation).ok_or_else(gone)?;
        if slot.0 != owner.identity {
            return Err(gone());
        }
        let live = self.live.get_mut(slot).ok_or_else(gone)?;
        if live.epoch != owner.epoch {
            return Err(gone());
        }
        let sent = live.submissions.get_mut(submission).ok_or_else(|| {
            Rejection::new(RejectionCode::Invalid, format!("no submission {submission:?} was sent"))
        })?;
        let outcome = match refusal {
            None => Delivery::Delivered,
            Some(reason) => Delivery::Refused { reason },
        };
        match &sent.delivery {
            Delivery::Pending => {}
            settled if *settled == outcome => return Ok(Acknowledged::AlreadySo),
            _ => {
                return Err(Rejection::new(
                    RejectionCode::Invalid,
                    "that submission was already acknowledged otherwise",
                ));
            }
        }
        sent.delivery = outcome.clone();
        Ok(Acknowledged::Receipt(Receipt {
            generation,
            submission: submission.to_string(),
            delivery: outcome,
        }))
    }

    /// The live generation at `owner`'s `key`.
    pub fn generation(&self, identity: &Identity, key: &str) -> Option<u64> {
        self.live.get(&(identity.clone(), key.to_string())).map(|live| live.generation)
    }

    pub fn spec(&self, generation: u64) -> Option<&OverlaySpec> {
        let slot = self.keys.get(&generation)?;
        self.live.get(slot).map(|live| &live.spec)
    }

    fn is_running(&self, owner: &Owner) -> bool {
        self.publishers
            .get(&owner.identity)
            .is_some_and(|known| known.running && known.epoch == owner.epoch)
    }

    fn end_identity(&mut self, identity: &Identity) -> Vec<Ended> {
        let slots: Vec<_> =
            self.live.keys().filter(|(owner, _)| owner == identity).cloned().collect();
        slots.iter().filter_map(|slot| self.end_slot(slot, EndReason::Removed)).collect()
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
            unacknowledged: unacknowledged(&live),
        })
    }

    fn live_mut(&mut self, generation: u64) -> Result<(String, &mut Live), Rejection> {
        let slot = self.keys.get(&generation).ok_or_else(gone)?;
        let key = slot.1.clone();
        let live = self.live.get_mut(slot).ok_or_else(gone)?;
        Ok((key, live))
    }
}

fn superseded() -> Rejection {
    Rejection::new(
        RejectionCode::Stale,
        "this load or connection of the publisher is not the running one",
    )
}

fn unacknowledged(live: &Live) -> Vec<String> {
    live.submissions
        .iter()
        .filter(|(_, sent)| sent.delivery == Delivery::Pending)
        .map(|(id, _)| id.clone())
        .collect()
}

fn uncertain(generation: u64, submissions: &[String]) -> Vec<Receipt> {
    submissions
        .iter()
        .map(|submission| Receipt {
            generation,
            submission: submission.clone(),
            delivery: Delivery::Uncertain {
                reason: "the card ended before its publisher acknowledged the submission".into(),
            },
        })
        .collect()
}

fn answer_id(what: &str, id: &str) -> Result<(), Rejection> {
    if id.is_empty() || id.len() > MAX_ANSWER_ID_BYTES {
        return Err(Rejection::new(
            RejectionCode::Invalid,
            format!("a {what} needs an id of 1 to {MAX_ANSWER_ID_BYTES} bytes"),
        ));
    }
    Ok(())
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
