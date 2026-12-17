use std::collections::{BTreeMap, VecDeque};

use flexid::{RandomError, RandomSource};
use serde_json::json;
use zeno_core::overlay::{
    self, Context, Draft, Effect, EndReason, Feedback, Identity, Ledger, Limits, Notice, Owner,
    PaneRef, Rejection, Responded, Scope, Signal, Submission, SuspendReason,
};

use crate::host::{Json, JsonMap};

#[derive(Debug, Default)]
pub(super) struct Overlays {
    ledger: Ledger,
    entries: BTreeMap<u64, (Owner, String, Draft)>,
    notices: VecDeque<(Identity, Notice)>,
    random: Numbers,
    response: u64,
    invocation: u64,
    #[cfg(test)]
    pub(super) features: Option<overlay::Features>,
    #[cfg(test)]
    pub(super) receipts: Vec<overlay::Receipt>,
}

#[derive(Debug, Default)]
struct Numbers(u64);

impl RandomSource for Numbers {
    fn fill_bytes(&mut self, bytes: &mut [u8]) -> Result<(), RandomError> {
        self.0 += 1;
        for (byte, next) in bytes.iter_mut().zip(self.0.to_le_bytes().into_iter().cycle()) {
            *byte = next;
        }
        Ok(())
    }
}

impl Overlays {
    pub(super) fn begin(&mut self, owner: &Owner) {
        if let Ok(ended) = self.ledger.begin(owner) {
            self.withdraw(ended);
        }
    }

    pub(super) fn retire(&mut self, owner: &Owner) {
        let ended = self.ledger.retire(owner);
        self.withdraw(ended);
    }

    pub(super) fn put(
        &mut self,
        owner: &Owner,
        scope: Scope<'_>,
        key: &str,
        mut draft: Draft,
        now_ms: u64,
        by_person: bool,
    ) -> Result<(u64, String), Rejection> {
        let limits = Limits::default();
        let features = overlay::RUNTIME;
        #[cfg(test)]
        let features = self.features.unwrap_or(features);
        let mut spec =
            overlay::validate(key, &draft, &Context { scope, features, limits: &limits })?;
        // As a daemon does, so a plugin's test sees the emphasis its card would be drawn with.
        let granted = overlay::granted_emphasis(spec.emphasis, &limits, by_person);
        if granted != spec.emphasis {
            spec.emphasis = granted;
            draft.emphasis = Some(granted.name().to_string());
        }
        let accepted = self.ledger.put(owner, key, spec, now_ms, &limits, &mut self.random)?;
        for ended in accepted.ended {
            self.ended(&ended);
        }
        self.entries.insert(accepted.generation, (owner.clone(), key.to_string(), draft));
        Ok((accepted.generation, accepted.handle.as_str().to_string()))
    }

    pub(super) fn remove(&mut self, owner: &Owner, key: &str) {
        if let Some(ended) = self.ledger.remove(owner, key) {
            self.ended(&ended);
        }
    }

    pub(super) fn respond(
        &mut self,
        handle: &str,
        generation: u64,
        button: &str,
    ) -> Result<(), Rejection> {
        self.response += 1;
        if let Responded::Delivered(feedback) =
            self.ledger.respond(handle, generation, button, &format!("test-{}", self.response))?
        {
            self.tell(feedback);
        }
        Ok(())
    }

    pub(super) fn ack(
        &mut self,
        owner: &Owner,
        generation: u64,
        submission: &str,
        refusal: Option<String>,
    ) {
        let acknowledged = self.ledger.acknowledge(owner, generation, submission, refusal);
        #[cfg(test)]
        if let Ok(overlay::Acknowledged::Receipt(receipt)) = acknowledged {
            self.receipts.push(receipt);
        }
        #[cfg(not(test))]
        let _ = acknowledged;
    }

    pub(super) fn current(&self) -> Vec<Json> {
        self.entries
            .iter()
            .map(|(&generation, (owner, key, draft))| {
                let plugin = match &owner.identity {
                    Identity::Plugin { name, .. } => name.as_str(),
                    Identity::Connection { .. } => "",
                };
                json!({ "key": key, "generation": generation, "plugin": plugin, "spec": draft })
            })
            .collect()
    }

    pub(super) fn take(&mut self, now_ms: u64) -> Option<(Identity, Notice)> {
        for ended in self.ledger.expire(now_ms) {
            self.ended(&ended);
        }
        self.notices.pop_front()
    }

    pub(super) fn action(&mut self, key: &str, button: &str) -> Result<(), String> {
        let generation = self.generation(key, None)?;
        let feedback = self.ledger.press(generation, button).map_err(|why| why.reason)?;
        self.tell(feedback);
        Ok(())
    }

    pub(super) fn feedback(&mut self, key: &str, fields: &JsonMap) -> Result<(), String> {
        let word = |name: &str| fields.get(name).and_then(Json::as_str);
        if word("signal") == Some("resync") {
            let owners = self
                .entries
                .values()
                .map(|(owner, _, _)| owner.identity.clone())
                .collect::<std::collections::BTreeSet<_>>();
            self.notices.extend(owners.into_iter().map(|identity| (identity, Notice::Resync)));
            return Ok(());
        }
        let generation = self.generation(key, fields.get("generation").and_then(Json::as_u64))?;
        let signal = match word("signal") {
            Some("visible") => Signal::Visible {
                window: word("window").ok_or("visible requires window")?.to_string(),
                tab: word("tab").map(str::to_string),
            },
            Some("suspended") => Signal::Suspended {
                reason: match word("reason") {
                    Some("covered") => SuspendReason::Covered,
                    Some("folded") => SuspendReason::Folded,
                    Some("hidden") => SuspendReason::Hidden,
                    _ => return Err("suspended requires covered, folded or hidden".into()),
                },
            },
            Some("dismissed") => {
                let dismissed = self.ledger.dismiss(generation).ok_or("overlay is gone")?;
                self.tell(dismissed.feedback);
                self.entries.remove(&generation);
                return Ok(());
            }
            Some("ended") => {
                let reason = match word("reason") {
                    Some("target_gone") => EndReason::TargetGone,
                    Some("window_closed") => EndReason::WindowClosed,
                    Some("needs_window") => EndReason::NeedsWindow,
                    Some("expired") => EndReason::Expired,
                    Some("removed") => EndReason::Removed,
                    Some("replaced") => EndReason::Replaced,
                    _ => return Err("unknown overlay end reason".into()),
                };
                let ended = self.ledger.end(generation, reason).ok_or("overlay is gone")?;
                self.ended(&ended);
                return Ok(());
            }
            Some("applied") => {
                let draft = self.entries.get(&generation).ok_or("overlay is gone")?.2.clone();
                self.applied_signal(fields, &draft)?
            }
            Some("button") => return self.action(key, word("button").ok_or("button is required")?),
            Some("submitted") => {
                let submission = Submission {
                    id: word("submission").ok_or("submission id is required")?.to_string(),
                    choice: word("choice").map(str::to_string),
                    text: word("text").map(str::to_string),
                };
                let feedback =
                    self.ledger.submit(generation, submission).map_err(|why| why.reason)?;
                self.tell(feedback);
                return Ok(());
            }
            _ => return Err("unknown overlay feedback signal".into()),
        };
        self.tell(Feedback { key: key.to_string(), generation, signal });
        Ok(())
    }

    pub(super) fn applied(&mut self, key: &str, fields: &JsonMap) -> Result<(), String> {
        let live_generation = self.generation(key, None)?;
        let (owner, _, draft) =
            self.entries.get(&live_generation).cloned().ok_or("overlay is gone")?;
        let generation = fields.get("generation").and_then(Json::as_u64).unwrap_or(live_generation);
        let signal = self.applied_signal(fields, &draft)?;
        let feedback = Feedback { key: key.to_string(), generation, signal };
        self.notices.push_back((owner.identity, Notice::Overlay(feedback)));
        Ok(())
    }

    fn applied_signal(&mut self, fields: &JsonMap, draft: &Draft) -> Result<Signal, String> {
        let word = |name: &str| fields.get(name).and_then(Json::as_str);
        let effect_name =
            word("effect").or(draft.observe.as_deref()).ok_or("applied requires effect")?;
        let effect = Effect::from_name(effect_name)
            .ok_or_else(|| format!("unknown overlay effect `{effect_name}`"))?;
        let subject = Self::applied_subject(fields, draft)?;
        let invocation = if let Some(id) = word("invocation") {
            id.to_string()
        } else {
            self.invocation += 1;
            format!("test-inv-{}", self.invocation)
        };
        Ok(Signal::Applied { effect, invocation, subject })
    }

    fn applied_subject(fields: &JsonMap, draft: &Draft) -> Result<PaneRef, String> {
        match fields.get("subject") {
            Some(Json::Object(map)) => Ok(PaneRef {
                daemon: map
                    .get("daemon")
                    .and_then(Json::as_str)
                    .ok_or("applied subject requires daemon")?
                    .to_string(),
                pane: map
                    .get("pane")
                    .and_then(Json::as_str)
                    .ok_or("applied subject requires pane")?
                    .to_string(),
            }),
            Some(_) => Err("applied subject must be a table of daemon and pane".into()),
            None => Ok(PaneRef {
                daemon: draft.at.daemon.clone().ok_or("applied requires subject")?,
                pane: draft.at.pane.clone().ok_or("applied requires subject")?,
            }),
        }
    }

    fn generation(&self, key: &str, expected: Option<u64>) -> Result<u64, String> {
        self.entries
            .iter()
            .find(|(generation, (_, held, _))| {
                held == key && expected.is_none_or(|expected| expected == **generation)
            })
            .map(|(generation, _)| *generation)
            .ok_or_else(|| format!("no live overlay for {key}"))
    }

    fn withdraw(&mut self, ended: Vec<overlay::Ended>) {
        for end in ended {
            self.entries.remove(&end.generation);
            self.notices.retain(|(owner, _)| *owner != end.identity);
        }
    }

    fn ended(&mut self, ended: &overlay::Ended) {
        self.tell(ended.feedback());
        self.entries.remove(&ended.generation);
    }

    fn tell(&mut self, feedback: Feedback) {
        if let Some((owner, _, _)) = self.entries.get(&feedback.generation) {
            self.notices.push_back((owner.identity.clone(), Notice::Overlay(feedback)));
        }
    }
}
