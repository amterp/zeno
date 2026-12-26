use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use flexid::OsRandom;
use prost::Message;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::overlay::{
    self, Acknowledged, Context, Delivery, Draft, EndReason, Features, Feedback, Identity, Ledger,
    Limits, Notice, Owner, Receipt, Rejection, RejectionCode, Responded, Scope, Signal, Submission,
    SuspendReason,
};
use zeno_daemon_proto::{
    self as proto, answer::Detail, control_message, overlay as wire, overlay_request::Request,
    overlay_stream::Change, report_overlay::Report,
};

use crate::control::Outbox;
use crate::session::Reply;

const MAX_PUBLICATIONS: usize = 256;
const MAX_PLUGIN_FEEDBACK: usize = 256;
const MAX_REPLACED: usize = 256;
const MAX_REPLACEMENT_HOPS: usize = 16;

#[derive(Debug, Default)]
pub(crate) struct Overlays {
    ledger: Ledger,
    publications: BTreeMap<u64, Publication>,
    /// Generations replaced in place, so that a press on its way while a card's status changes
    /// still counts on the replacement, when that asks the same thing.
    replaced: HashMap<u64, Replaced>,
    replaced_order: VecDeque<u64>,
    subscribers: BTreeMap<u64, Subscriber>,
    app_features: BTreeMap<u64, Features>,
    connections: HashMap<u64, (Outbox, bool)>,
    notices: HashMap<Identity, VecDeque<Notice>>,
    submissions: HashMap<(u64, String), u64>,
    stream_epoch: u64,
    /// `[plugin_ui]`, as the last plugin settings an app pushed set it.
    limits: Limits,
}

#[derive(Debug)]
struct Replaced {
    next_generation: u64,
    answerer: Option<u64>,
    was_visible: bool,
    spec: overlay::OverlaySpec,
    pressed: Option<String>,
}

#[derive(Debug)]
struct Publication {
    owner: Owner,
    wire: proto::OverlayPublication,
    spec: overlay::OverlaySpec,
    /// The button last pressed on this generation. Its repeat, as in a double-click, must not
    /// count on the card the first press brought up.
    pressed: Option<String>,
    needed: Features,
    interactive: bool,
    answerer: Option<u64>,
    visible: bool,
    /// The subscriber for which the replaced generation was visible, bridging button presses
    /// until the replacement's own Visible report arrives.
    inherited_visible: Option<u64>,
    applied: bool,
    expires_at_ms: Option<u64>,
}

#[derive(Debug)]
struct Subscriber {
    outbox: Outbox,
    features: Features,
    foreground: bool,
    epoch: u64,
    sequence: u64,
}

impl Publication {
    fn for_subscriber(&self, id: u64, features: Features) -> Option<proto::OverlayPublication> {
        let answerable = self.answerer == Some(id);
        if !features.covers(self.needed) || (self.interactive && !answerable) {
            return None;
        }
        Some(proto::OverlayPublication { answerable, ..self.wire.clone() })
    }
}

impl Overlays {
    pub(crate) fn connection(outbox: &Outbox) -> Owner {
        Owner { identity: Identity::Connection { id: outbox.id }, epoch: outbox.id }
    }

    pub(crate) fn begin(&mut self, owner: &Owner) -> Result<(), Rejection> {
        let ended = self.ledger.begin(owner)?;
        for end in ended {
            self.withdraw(end.generation, end.reason, end.receipts());
        }
        self.notices.remove(&owner.identity);
        Ok(())
    }

    pub(crate) fn retire(&mut self, owner: &Owner) {
        let ended = self.ledger.retire(owner);
        for end in ended {
            self.withdraw(end.generation, end.reason, end.receipts());
        }
        self.notices.remove(&owner.identity);
    }

    pub(crate) fn app_subscribed(&mut self, id: u64, features: Features) {
        self.app_features.insert(id, features);
        let unfollowed = if let Some(following) = self.subscribers.get(&id) {
            following.features != features
        } else {
            false
        };
        if unfollowed {
            self.subscribers.remove(&id);
            self.reassign();
        }
    }

    pub(crate) fn disconnect(&mut self, outbox: &Outbox) {
        let owner = Self::connection(outbox);
        self.connections.remove(&outbox.id);
        self.app_features.remove(&outbox.id);
        self.retire(&owner);
        self.submissions.retain(|_, subscriber| *subscriber != outbox.id);
        if self.subscribers.remove(&outbox.id).is_some() {
            self.reassign();
        }
    }

    pub(crate) fn take_notices(&mut self) -> HashMap<Identity, VecDeque<Notice>> {
        std::mem::take(&mut self.notices)
    }

    pub(crate) fn next_deadline_ms(&self) -> Option<u64> {
        self.publications.values().filter_map(|publication| publication.expires_at_ms).min()
    }

    pub(crate) fn handoff(&mut self) {
        self.end_where(EndReason::Removed, |_| true);
        self.notices.clear();
        self.replaced.clear();
        self.replaced_order.clear();
    }

    pub(crate) fn expire(&mut self, now_ms: u64) {
        for ended in self.ledger.expire(now_ms) {
            self.ended(&ended);
        }
    }

    pub(crate) fn close_pane(&mut self, daemon: &str, pane: &str) {
        self.end_where(EndReason::TargetGone, |spec| {
            spec.anchor.target.subject().is_some_and(|id| id.daemon == daemon && id.pane == pane)
        });
    }

    pub(crate) fn close_window(&mut self, window: &str) {
        self.end_where(EndReason::WindowClosed, |spec| spec.window.as_deref() == Some(window));
    }

    fn end_where(&mut self, reason: EndReason, matches: impl Fn(&overlay::OverlaySpec) -> bool) {
        let ended: Vec<_> = self
            .publications
            .keys()
            .copied()
            .filter(|generation| self.ledger.spec(*generation).is_some_and(&matches))
            .collect();
        for generation in ended {
            self.end(generation, reason);
        }
    }

    /// Takes `[plugin_ui]` for every publication from now on. What is published already stays.
    pub(crate) fn configure(&mut self, limits: Limits) {
        self.limits = limits;
    }

    /// Publishes `draft` under `key`. `by_person` says the publisher is answering something the
    /// person at a window just did - running an interactive action, or pressing a card's button -
    /// the only case a spotlight may dim the workspace.
    #[expect(clippy::too_many_arguments, reason = "every publisher's one way in")]
    pub(crate) fn publish(
        &mut self,
        owner: &Owner,
        label: &str,
        key: &str,
        draft: &Draft,
        scope: Scope<'_>,
        now_ms: u64,
        by_person: bool,
    ) -> Result<proto::OverlayAccepted, Rejection> {
        let limits = self.limits.clone();
        let mut spec = overlay::validate(
            key,
            draft,
            &Context { scope, features: overlay::RUNTIME, limits: &limits },
        )?;
        spec.emphasis = overlay::granted_emphasis(spec.emphasis, &limits, by_person);
        self.publish_validated(owner, label, key, spec, now_ms, &limits)
    }

    fn publish_validated(
        &mut self,
        owner: &Owner,
        label: &str,
        key: &str,
        spec: overlay::OverlaySpec,
        now_ms: u64,
        limits: &Limits,
    ) -> Result<proto::OverlayAccepted, Rejection> {
        self.expire(now_ms);
        let needed = Features::required_by(&spec);
        let answerer = self.answerer(needed);
        if answerer.is_none()
            && !self.app_features.is_empty()
            && !self.app_features.values().any(|features| features.covers(needed))
        {
            let offered = self
                .app_features
                .values()
                .copied()
                .max_by_key(|features| features.negotiate(needed).iter().count())
                .unwrap_or_default();
            overlay::require_features(&spec, offered)?;
        }
        let interactive = spec.observe.is_some()
            || spec
                .card
                .as_ref()
                .is_some_and(|card| card.is_interactive() || !card.actions.is_empty());
        if self.publications.len() >= MAX_PUBLICATIONS
            && self.ledger.generation(&owner.identity, key).is_none()
        {
            return Err(Rejection::new(
                RejectionCode::Limit,
                "this daemon is holding too many overlays",
            ));
        }
        let expires_at_ms = spec.ttl_ms.map(|ttl_ms| now_ms.saturating_add(ttl_ms));
        let role = spec.anchor.target.role();
        let spec_wire = wire::to_wire(&spec);
        let accepted = self.ledger.put(owner, key, spec.clone(), now_ms, limits, &mut OsRandom)?;
        let generation = accepted.generation;
        let publisher = match &owner.identity {
            Identity::Connection { .. } => {
                proto::overlay_publisher::Identity::Client(label.chars().take(64).collect())
            }
            Identity::Plugin { name, source } => {
                proto::overlay_publisher::Identity::Plugin(proto::OverlayPlugin {
                    name: name.clone(),
                    source: source.clone(),
                })
            }
        };
        let mut entry = Publication {
            owner: owner.clone(),
            wire: proto::OverlayPublication {
                key: key.to_string(),
                generation,
                publisher: Some(proto::OverlayPublisher {
                    identity: Some(publisher),
                    epoch: owner.epoch,
                }),
                spec: Some(spec_wire),
                answerable: false,
            },
            spec,
            pressed: None,
            needed,
            interactive,
            answerer,
            visible: false,
            inherited_visible: None,
            applied: false,
            expires_at_ms,
        };
        self.retire_ended(accepted.ended, generation, answerer, &mut entry);
        for (&id, subscriber) in &mut self.subscribers {
            if let Some(publication) = entry.for_subscriber(id, subscriber.features) {
                subscriber.send(Change::Upsert(Box::new(publication)));
            }
        }
        self.publications.insert(generation, entry);
        log::debug(
            "overlay.published",
            fields! {
                "generation" => generation, "publisher_epoch" => owner.epoch, "role" => role.name(),
            },
        );
        if interactive && answerer.is_none() {
            self.end(generation, EndReason::NeedsWindow);
        }
        Ok(proto::OverlayAccepted {
            key: key.to_string(),
            generation,
            handle: accepted.handle.as_str().to_string(),
        })
    }

    fn retire_ended(
        &mut self,
        ended_list: Vec<overlay::Ended>,
        generation: u64,
        answerer: Option<u64>,
        entry: &mut Publication,
    ) {
        for ended in ended_list {
            self.feedback(ended.feedback());
            for receipt in ended.receipts() {
                self.receipt(&receipt);
            }
            let Some(previous) = self.publications.remove(&ended.generation) else { continue };
            if ended.reason == EndReason::Replaced {
                let was_visible =
                    previous.visible || previous.inherited_visible == previous.answerer;
                if was_visible && previous.answerer == answerer {
                    entry.inherited_visible = answerer;
                }
                self.record_replaced(
                    ended.generation,
                    Replaced {
                        next_generation: generation,
                        answerer: previous.answerer,
                        was_visible,
                        spec: previous.spec.clone(),
                        pressed: previous.pressed.clone(),
                    },
                );
            }
            for (&id, subscriber) in &mut self.subscribers {
                if previous.for_subscriber(id, subscriber.features).is_some()
                    && entry.for_subscriber(id, subscriber.features).is_none()
                {
                    subscriber.send(withdrawn(ended.generation, ended.reason));
                }
            }
        }
    }

    pub(crate) fn remove(&mut self, owner: &Owner, key: &str) {
        if let Some(ended) = self.ledger.remove(owner, key) {
            self.ended(&ended);
        }
    }

    pub(crate) fn respond(&mut self, asked: &proto::RespondOverlay) -> Result<bool, Rejection> {
        match self.ledger.respond(
            &asked.handle,
            asked.generation,
            &asked.button,
            &asked.response,
        )? {
            Responded::AlreadySo => Ok(false),
            Responded::Delivered(feedback) => {
                self.feedback(feedback);
                Ok(true)
            }
        }
    }

    pub(crate) fn ack(
        &mut self,
        owner: &Owner,
        asked: proto::AckSubmission,
    ) -> Result<bool, Rejection> {
        match self.ledger.acknowledge(owner, asked.generation, &asked.submission, asked.refusal)? {
            Acknowledged::AlreadySo => Ok(false),
            Acknowledged::Receipt(receipt) => {
                self.receipt(&receipt);
                Ok(true)
            }
        }
    }

    pub(crate) fn begin_connection(
        &mut self,
        outbox: &Outbox,
        public: bool,
    ) -> Result<Owner, Rejection> {
        let owner = Self::connection(outbox);
        if !self.connections.contains_key(&outbox.id) {
            self.begin(&owner)?;
            self.connections.insert(outbox.id, (outbox.clone(), public));
        }
        Ok(owner)
    }

    pub(crate) fn follow(
        &mut self,
        outbox: &Outbox,
        features: Features,
        foreground: bool,
    ) -> Reply {
        if !features.contains(overlay::Feature::Placement) {
            return refused(Rejection::new(
                RejectionCode::PeerTooOld,
                "subscribe with overlay placement before following",
            ));
        }
        if self
            .subscribers
            .get(&outbox.id)
            .is_some_and(|previous| previous.foreground == foreground)
        {
            let owners: BTreeSet<_> = self
                .publications
                .values()
                .filter(|publication| publication.answerer == Some(outbox.id))
                .map(|publication| publication.owner.identity.clone())
                .collect();
            for owner in owners {
                self.notify_owner(&owner, Notice::Resync);
            }
        }
        self.app_features.insert(outbox.id, features);
        self.stream_epoch += 1;
        for publication in self.publications.values_mut() {
            if publication.answerer == Some(outbox.id) {
                publication.visible = false;
                publication.inherited_visible = None;
            }
        }
        self.subscribers.insert(
            outbox.id,
            Subscriber {
                outbox: outbox.clone(),
                features,
                foreground,
                epoch: self.stream_epoch,
                sequence: 0,
            },
        );
        self.reassign();
        let publications = self
            .publications
            .values()
            .filter_map(|publication| publication.for_subscriber(outbox.id, features))
            .collect();
        if let Some(subscriber) = self.subscribers.get_mut(&outbox.id) {
            subscriber.send(Change::Snapshot(proto::OverlaySnapshot { publications }));
        }
        Reply::done()
    }

    fn answerer(&self, needed: Features) -> Option<u64> {
        self.subscribers
            .values()
            .filter(|s| s.features.covers(needed))
            .max_by_key(|s| (s.foreground, s.epoch))
            .map(|s| s.outbox.id)
    }

    fn reassign(&mut self) {
        let changes: Vec<_> = self
            .publications
            .iter()
            .filter_map(|(&generation, publication)| {
                let next = self.answerer(publication.needed);
                (publication.answerer != next).then_some((generation, next))
            })
            .collect();
        for (generation, next) in changes {
            let publication = self.publications.get_mut(&generation).expect("live publication");
            if publication.interactive && next.is_none() {
                self.end(generation, EndReason::NeedsWindow);
                continue;
            }
            let previous = std::mem::replace(&mut publication.answerer, next);
            publication.visible = false;
            publication.inherited_visible = None;
            if let Some(old) = previous.and_then(|id| self.subscribers.get_mut(&id)) {
                if publication.interactive {
                    old.send(withdrawn(generation, EndReason::NeedsWindow));
                } else {
                    old.send(Change::Upsert(Box::new(publication.wire.clone())));
                }
            }
            if let Some(new) = next.and_then(|id| self.subscribers.get_mut(&id)) {
                new.send(Change::Upsert(Box::new(proto::OverlayPublication {
                    answerable: true,
                    ..publication.wire.clone()
                })));
            }
        }
    }

    pub(crate) fn report(
        &mut self,
        id: u64,
        asked: proto::ReportOverlay,
    ) -> Result<Option<Receipt>, Rejection> {
        let generation = asked.generation;
        let stale =
            || Rejection::new(RejectionCode::Stale, "this stream cannot answer that generation");
        let subscriber = self
            .subscribers
            .get(&id)
            .filter(|s| s.epoch == asked.stream_epoch)
            .ok_or_else(stale)?;
        let subscriber_features = subscriber.features;
        if let Some(Report::Button(button)) = &asked.report
            && !self.publications.contains_key(&generation)
        {
            self.press_replaced(generation, id, subscriber_features, &button.button)?;
            return Ok(None);
        }
        let publication = self
            .publications
            .get_mut(&generation)
            .filter(|entry| entry.answerer == Some(id) && subscriber_features.covers(entry.needed))
            .ok_or_else(stale)?;
        let spec = self.ledger.spec(generation).ok_or_else(stale)?;
        let signal = match asked.report {
            Some(Report::Visible(visible)) => report_visible(publication, spec, visible)?,
            Some(Report::Suspended(suspended)) => report_suspended(publication, suspended)?,
            Some(Report::Applied(applied)) => report_applied(publication, spec, applied)?,
            Some(Report::Button(button))
                if publication.visible || publication.inherited_visible == Some(id) =>
            {
                let feedback = self.ledger.press(generation, &button.button)?;
                publication.pressed = Some(button.button);
                self.feedback(feedback);
                return Ok(None);
            }
            Some(Report::Submitted(submitted)) if publication.visible => {
                let submission = submitted.submission;
                let feedback = self.ledger.submit(
                    generation,
                    Submission {
                        id: submission.clone(),
                        choice: submitted.choice,
                        text: submitted.text,
                    },
                )?;
                self.submissions.insert((generation, submission.clone()), id);
                self.feedback(feedback);
                return Ok(Some(Receipt { generation, submission, delivery: Delivery::Pending }));
            }
            Some(Report::Dismissed(_)) if publication.visible => {
                let dismissed = self.ledger.dismiss(generation).ok_or_else(stale)?;
                self.feedback(dismissed.feedback);
                self.withdraw(generation, EndReason::Removed, dismissed.receipts);
                return Ok(None);
            }
            _ => return Err(stale()),
        };
        let feedback = Feedback { key: publication.wire.key.clone(), generation, signal };
        self.feedback(feedback);
        Ok(None)
    }

    fn record_replaced(&mut self, generation: u64, info: Replaced) {
        self.replaced.insert(generation, info);
        self.replaced_order.push_back(generation);
        while self.replaced_order.len() > MAX_REPLACED {
            if let Some(oldest) = self.replaced_order.pop_front() {
                self.replaced.remove(&oldest);
            }
        }
    }

    /// Counts a press on a replaced generation for the card now under its key, or ignores one
    /// that repeats a press already counted.
    fn press_replaced(
        &mut self,
        generation: u64,
        subscriber_id: u64,
        features: Features,
        button_id: &str,
    ) -> Result<(), Rejection> {
        let stale =
            || Rejection::new(RejectionCode::Stale, "this stream cannot answer that generation");
        let replaced = self
            .replaced
            .get(&generation)
            .filter(|old| old.was_visible && old.answerer == Some(subscriber_id))
            .ok_or_else(stale)?;
        if replaced.pressed.as_deref() == Some(button_id) {
            return Ok(());
        }
        let target = self.asking_the_same(replaced, subscriber_id, features).ok_or_else(stale)?;
        let feedback = self.ledger.press(target, button_id)?;
        if let Some(live) = self.publications.get_mut(&target) {
            live.pressed = Some(button_id.to_string());
        }
        if let Some(replaced) = self.replaced.get_mut(&generation) {
            replaced.pressed = Some(button_id.to_string());
        }
        self.feedback(feedback);
        Ok(())
    }

    /// The live card that took the place of `first`, if it asks the same thing.
    fn asking_the_same(
        &self,
        first: &Replaced,
        subscriber_id: u64,
        features: Features,
    ) -> Option<u64> {
        let mut current = first.next_generation;
        for _ in 0..MAX_REPLACEMENT_HOPS {
            if let Some(live) = self.publications.get(&current) {
                return (live.answerer == Some(subscriber_id)
                    && features.covers(live.needed)
                    && live.spec.asks_the_same_as(&first.spec))
                .then_some(current);
            }
            let hop = self.replaced.get(&current)?;
            if hop.answerer != Some(subscriber_id) {
                return None;
            }
            current = hop.next_generation;
        }
        None
    }

    fn feedback(&mut self, feedback: Feedback) {
        let Some(publication) = self.publications.get(&feedback.generation) else { return };
        let owner = publication.owner.identity.clone();
        self.notify_owner(&owner, Notice::Overlay(feedback));
    }

    fn notify_owner(&mut self, owner: &Identity, notice: Notice) {
        match owner {
            Identity::Connection { id } => {
                let Some((outbox, public)) = self.connections.get(id) else { return };
                let feedback = wire::feedback_to_wire(&notice);
                if *public {
                    let feedback =
                        zeno_api::OverlayFeedback::decode(feedback.encode_to_vec().as_slice())
                            .expect("the API and daemon feedback wire shapes match");
                    let message = zeno_api::DaemonMessage {
                        message: Some(zeno_api::daemon_message::Message::OverlayFeedback(feedback)),
                    };
                    outbox.push(message.encode_to_vec().into());
                } else {
                    send(outbox, control_message::Message::OverlayFeedback(feedback));
                }
            }
            identity @ Identity::Plugin { .. } => {
                let pending = self.notices.entry(identity.clone()).or_default();
                if pending.len() >= MAX_PLUGIN_FEEDBACK {
                    pending.clear();
                    pending.push_back(Notice::Resync);
                } else {
                    pending.push_back(notice);
                }
            }
        }
    }

    fn end(&mut self, generation: u64, reason: EndReason) {
        if let Some(ended) = self.ledger.end(generation, reason) {
            self.ended(&ended);
        }
    }

    fn ended(&mut self, ended: &overlay::Ended) {
        self.feedback(ended.feedback());
        self.withdraw(ended.generation, ended.reason, ended.receipts());
    }

    fn withdraw(&mut self, generation: u64, reason: EndReason, receipts: Vec<Receipt>) {
        log::debug(
            "overlay.withdrawn",
            fields! { "generation" => generation, "reason" => reason.name() },
        );
        for receipt in receipts {
            self.receipt(&receipt);
        }
        let Some(publication) = self.publications.remove(&generation) else { return };
        for (&id, subscriber) in &mut self.subscribers {
            if publication.for_subscriber(id, subscriber.features).is_some() {
                subscriber.send(withdrawn(generation, reason));
            }
        }
    }

    fn receipt(&mut self, receipt: &Receipt) {
        if let Some(id) = self.submissions.remove(&(receipt.generation, receipt.submission.clone()))
            && let Some(subscriber) = self.subscribers.get_mut(&id)
        {
            subscriber.send(Change::Receipt(wire::receipt_to_wire(receipt)));
        }
    }

    pub(crate) fn control(
        &mut self,
        outbox: &Outbox,
        client: &str,
        request: proto::OverlayRequest,
        session: &crate::session::Session,
        now_ms: u64,
    ) -> Reply {
        let owner = Self::connection(outbox);
        let started = crate::clock::machine_now();
        let result = match request.request {
            Some(Request::Put(put)) => put
                .spec
                .as_ref()
                .ok_or_else(missing_spec)
                .and_then(|spec| {
                    let mut draft = wire::draft(spec);
                    let scope = session.overlay_scope();
                    session.resolve_overlay_pane(&mut draft, scope)?;
                    let owner = self.begin_connection(outbox, false)?;
                    self.publish(&owner, client, &put.key, &draft, scope, now_ms, false)
                })
                .map(|accepted| detail(Detail::OverlayAccepted(accepted))),
            Some(Request::Remove(remove)) => {
                self.remove(&owner, &remove.key);
                Ok(Reply::done())
            }
            Some(Request::Respond(respond))
                if matches!(session.overlay_scope(), Scope::Workstation) =>
            {
                self.respond(&respond).map(outcome)
            }
            Some(Request::Respond(_)) => Err(Rejection::new(
                RejectionCode::WrongScope,
                "scripted responses require a workstation connection",
            )),
            Some(Request::Follow(follow)) => {
                Ok(self.follow(outbox, session.overlay_features(outbox.id), follow.foreground))
            }
            Some(Request::Report(report)) => self.report(outbox.id, report).map(|receipt| {
                receipt.map_or_else(Reply::done, |receipt| {
                    detail(Detail::OverlayReceipt(wire::receipt_to_wire(&receipt)))
                })
            }),
            Some(Request::Ack(ack)) => self.ack(&owner, ack).map(outcome),
            None => Ok(Reply::unsupported()),
        };
        if let Err(rejection) = &result {
            log::debug(
                "overlay.rejected",
                fields! {
                    "connection" => outbox.id, "reason" => rejection.code.name(),
                    "elapsed_us" => started.elapsed().as_micros(),
                },
            );
        }
        result.unwrap_or_else(refused)
    }
}

impl Subscriber {
    fn send(&mut self, change: Change) {
        if self.sequence == 0 && !matches!(change, Change::Snapshot(_)) {
            return;
        }
        self.sequence += 1;
        send(
            &self.outbox,
            control_message::Message::Overlays(proto::OverlayStream {
                stream_epoch: self.epoch,
                sequence: self.sequence,
                change: Some(change),
            }),
        );
    }
}

fn send(outbox: &Outbox, message: control_message::Message) {
    let frame: Arc<[u8]> = proto::ControlMessage { message: Some(message) }.encode_to_vec().into();
    outbox.push(frame);
}

fn withdrawn(generation: u64, reason: EndReason) -> Change {
    let notice = Notice::Overlay(Feedback {
        key: String::new(),
        generation,
        signal: Signal::Ended { reason },
    });
    Change::Withdrawn(proto::OverlayWithdrawn {
        generation,
        reason: wire::feedback_to_wire(&notice).end_reason,
    })
}

fn report_visible(
    publication: &mut Publication,
    spec: &overlay::OverlaySpec,
    visible: proto::OverlayVisible,
) -> Result<Signal, Rejection> {
    if visible.window.is_empty()
        || visible.window.len() > overlay::MAX_REF_BYTES
        || visible.tab.as_ref().is_some_and(|tab| tab.len() > overlay::MAX_REF_BYTES)
        || spec.window.as_ref().is_some_and(|w| *w != visible.window)
        || spec.tab.as_ref().is_some_and(|t| Some(t) != visible.tab.as_ref())
    {
        return Err(Rejection::new(
            RejectionCode::Stale,
            "this stream cannot answer that generation",
        ));
    }
    publication.visible = true;
    publication.inherited_visible = None;
    Ok(Signal::Visible { window: visible.window, tab: visible.tab })
}

fn report_suspended(
    publication: &mut Publication,
    suspended: proto::OverlaySuspended,
) -> Result<Signal, Rejection> {
    let reason = match suspended.reason() {
        proto::OverlaySuspendReason::Covered => SuspendReason::Covered,
        proto::OverlaySuspendReason::Folded => SuspendReason::Folded,
        proto::OverlaySuspendReason::Hidden => SuspendReason::Hidden,
        proto::OverlaySuspendReason::Unspecified => {
            return Err(Rejection::new(RejectionCode::Invalid, "unknown suspension reason"));
        }
    };
    publication.visible = false;
    publication.inherited_visible = None;
    Ok(Signal::Suspended { reason })
}

fn report_applied(
    publication: &mut Publication,
    spec: &overlay::OverlaySpec,
    applied: proto::OverlayApplied,
) -> Result<Signal, Rejection> {
    let stale =
        || Rejection::new(RejectionCode::Stale, "this stream cannot answer that generation");
    let effect = spec
        .observe
        .filter(|effect| effect.name() == effect_name(applied.effect))
        .filter(|_| !publication.applied)
        .ok_or_else(stale)?;
    let subject = spec
        .anchor
        .target
        .subject()
        .filter(|subject| {
            applied.subject.as_ref().is_some_and(|reported| {
                reported.daemon == subject.daemon && reported.pane == subject.pane
            })
        })
        .ok_or_else(stale)?
        .clone();
    if applied.invocation.is_empty() || applied.invocation.len() > overlay::MAX_ANSWER_ID_BYTES {
        return Err(Rejection::new(RejectionCode::Invalid, "invalid invocation id"));
    }
    publication.applied = true;
    Ok(Signal::Applied { effect, invocation: applied.invocation, subject })
}

fn effect_name(effect: i32) -> &'static str {
    match proto::OverlayEffect::try_from(effect) {
        Ok(proto::OverlayEffect::PaneSplitRight) => "pane.split_right",
        Ok(proto::OverlayEffect::PaneSelected) => "pane.selected",
        Ok(proto::OverlayEffect::TabZoomed) => "tab.zoomed",
        Ok(proto::OverlayEffect::TabUnzoomed) => "tab.unzoomed",
        Ok(proto::OverlayEffect::OmniBarOpened) => "omni_bar.opened",
        Ok(proto::OverlayEffect::PaneFloated) => "pane.floated",
        Ok(proto::OverlayEffect::TabCreated) => "tab.created",
        _ => "",
    }
}

pub(crate) fn missing_spec() -> Rejection {
    Rejection::new(RejectionCode::Invalid, "an overlay needs a spec")
}

fn refused(rejection: Rejection) -> Reply {
    let detail = Detail::OverlayRefused(proto::OverlayRefused {
        rejection: wire::rejection_to_wire(rejection.code).into(),
    });
    Reply { detail: Some(Box::new(detail)), ..Reply::refused(rejection.reason) }
}

fn detail(detail: Detail) -> Reply {
    Reply { detail: Some(Box::new(detail)), ..Reply::done() }
}

fn outcome(changed: bool) -> Reply {
    Reply {
        outcome: if changed { proto::Outcome::Done } else { proto::Outcome::AlreadySo },
        ..Reply::done()
    }
}

pub(crate) fn filter_rules(actions: &mut proto::PluginActions, features: Features) {
    let Some(rules) = actions.link_rules.as_mut() else { return };
    let context =
        Context { scope: Scope::LinkRule, features: overlay::RUNTIME, limits: &Limits::default() };
    rules.rules = std::mem::take(&mut rules.rules)
        .into_iter()
        .filter_map(|rule| {
            let preview = match &rule.overlay_preview {
                Some(preview) => Some(
                    overlay::validate_link_preview(&wire::link_preview_draft(preview), &context)
                        .ok()?,
                ),
                None => None,
            };
            wire::link_rule_for(features, rule, preview.as_ref())
        })
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    fn connection() -> (UnixStream, Outbox) {
        let (sent, received) = UnixStream::pair().unwrap();
        received.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        (received, Outbox::open(&sent).unwrap())
    }

    fn read(socket: &mut UnixStream) -> control_message::Message {
        proto::connection::receive::<proto::ControlMessage>(socket)
            .unwrap()
            .unwrap()
            .message
            .unwrap()
    }

    fn submission_receipt(socket: &mut UnixStream) -> proto::OverlayReceipt {
        let control_message::Message::Overlays(stream) = read(socket) else {
            panic!("expected the window's overlay stream")
        };
        let Some(Change::Receipt(receipt)) = stream.change else { panic!("expected a receipt") };
        receipt
    }

    #[test]
    fn a_submission_reaches_only_its_owner_and_disconnect_leaves_it_uncertain() {
        let mut overlays = Overlays::default();
        let (mut window, following) = connection();
        let (mut client, publishing) = connection();
        let (_, stranger) = connection();
        let owner = Overlays::connection(&publishing);
        let features = Features::all();
        overlays.begin(&owner).unwrap();
        overlays.connections.insert(publishing.id, (publishing.clone(), false));

        overlays.follow(&following, features, true);
        let control_message::Message::Overlays(snapshot) = read(&mut window) else {
            panic!("expected the first snapshot")
        };
        let spec: Draft = serde_json::from_str(
            r#"{
            "window":"window-1","at":{"role":"window","position":"center"},
            "card":{"title":"Reply","composer":{}}
        }"#,
        )
        .unwrap();
        let limits = Limits::default();
        let spec = overlay::validate(
            "reply",
            &spec,
            &Context { scope: Scope::Workstation, features, limits: &limits },
        )
        .unwrap();
        let card = overlays.publish_validated(&owner, "test", "reply", spec, 0, &limits).unwrap();
        assert!(matches!(read(&mut window), control_message::Message::Overlays(update)
            if matches!(update.change.as_ref(), Some(Change::Upsert(card)) if card.answerable)));
        let report = |report| proto::ReportOverlay {
            stream_epoch: snapshot.stream_epoch,
            generation: card.generation,
            report: Some(report),
        };
        overlays
            .report(
                following.id,
                report(Report::Visible(proto::OverlayVisible {
                    window: "window-1".into(),
                    tab: None,
                })),
            )
            .unwrap();
        assert!(matches!(read(&mut client), control_message::Message::OverlayFeedback(feedback)
            if feedback.signal() == proto::OverlaySignal::Visible));

        let send = |overlays: &mut Overlays, submission: &str| {
            let reported = Report::Submitted(proto::OverlaySubmitted {
                submission: submission.into(),
                choice: None,
                text: Some("The note".into()),
            });
            let receipt = overlays.report(following.id, report(reported)).unwrap().unwrap();
            assert_eq!(receipt.delivery, Delivery::Pending);
        };
        send(&mut overlays, "one");
        assert!(matches!(read(&mut client), control_message::Message::OverlayFeedback(feedback)
            if feedback.submission == "one"));
        let ack = proto::AckSubmission {
            generation: card.generation,
            submission: "one".into(),
            refusal: None,
        };
        assert_eq!(
            overlays.ack(&Overlays::connection(&stranger), ack.clone()).unwrap_err().code,
            RejectionCode::Stale
        );
        assert!(overlays.ack(&owner, ack.clone()).unwrap());
        assert!(!overlays.ack(&owner, ack).unwrap());
        assert_eq!(submission_receipt(&mut window).delivery(), proto::OverlayDelivery::Delivered);

        send(&mut overlays, "two");
        overlays.disconnect(&publishing);
        let receipt = submission_receipt(&mut window);
        assert_eq!(receipt.submission, "two");
        assert_eq!(receipt.delivery(), proto::OverlayDelivery::Uncertain);
        assert!(matches!(read(&mut window), control_message::Message::Overlays(update)
            if matches!(update.change.as_ref(), Some(Change::Withdrawn(ended)) if ended.generation == card.generation)));
    }

    #[test]
    fn a_press_across_a_replacement_counts_once_and_only_on_the_same_question() {
        let mut overlays = Overlays::default();
        let (mut window, following) = connection();
        let (mut client, publishing) = connection();
        let owner = Overlays::connection(&publishing);
        let features = Features::all();
        let limits = Limits::default();
        overlays.begin(&owner).unwrap();
        overlays.connections.insert(publishing.id, (publishing.clone(), false));

        overlays.follow(&following, features, true);
        let control_message::Message::Overlays(snapshot) = read(&mut window) else {
            panic!("expected snapshot")
        };

        let publish = |overlays: &mut Overlays, status: &str, title: &str| {
            let draft: Draft = serde_json::from_str(&format!(
                r#"{{
                    "window":"window-1","at":{{"role":"window","position":"top_right"}},
                    "card":{{"title":"{title}","status":"{status}","actions":[{{"id":"ok","label":"Confirm"}}]}}
                }}"#
            ))
            .unwrap();
            let spec = overlay::validate(
                "tour",
                &draft,
                &Context { scope: Scope::Workstation, features, limits: &limits },
            )
            .unwrap();
            overlays.publish_validated(&owner, "test", "tour", spec, 0, &limits).unwrap()
        };

        let press = |overlays: &mut Overlays, card: &proto::OverlayAccepted| {
            let report = Report::Button(proto::OverlayButtonPressed { button: "ok".into() });
            let asked = proto::ReportOverlay {
                stream_epoch: snapshot.stream_epoch,
                generation: card.generation,
                report: Some(report),
            };
            overlays.report(following.id, asked)
        };

        let gen1 = publish(&mut overlays, "waiting", "Delete the build folder?");
        let _ = read(&mut window);
        overlays
            .report(
                following.id,
                proto::ReportOverlay {
                    stream_epoch: snapshot.stream_epoch,
                    generation: gen1.generation,
                    report: Some(Report::Visible(proto::OverlayVisible {
                        window: "window-1".into(),
                        tab: None,
                    })),
                },
            )
            .unwrap();
        let _ = read(&mut client);

        // Only the status changes, so the question is the one the person read.
        let gen2 = publish(&mut overlays, "ready", "Delete the build folder?");
        let _ = read(&mut window);
        let _ = read(&mut client); // Ended(Replaced) for gen1

        // A press on gen1 before the app sees gen2 counts on gen2.
        press(&mut overlays, &gen1).unwrap();
        let control_message::Message::OverlayFeedback(feedback) = read(&mut client) else {
            panic!("expected button feedback")
        };
        assert_eq!(feedback.generation, gen2.generation);
        assert_eq!(feedback.signal(), proto::OverlaySignal::Button);
        assert_eq!(feedback.button, "ok");

        // The second click of a double-click names gen1 too, and counts for nothing.
        press(&mut overlays, &gen1).unwrap();

        // The same button under another question is one the person has not answered.
        let gen3 = publish(&mut overlays, "ready", "Delete the database?");
        let _ = read(&mut window);
        let control_message::Message::OverlayFeedback(feedback) = read(&mut client) else {
            panic!("expected gen2 to end")
        };
        assert_eq!(feedback.generation, gen2.generation, "the repeated press reached the client");
        assert_ne!(feedback.signal(), proto::OverlaySignal::Button);
        let gen4 = publish(&mut overlays, "ready", "Delete the archive?");
        assert_ne!(gen3.generation, gen4.generation);
        let _ = read(&mut window);
        let _ = read(&mut client);
        let err = press(&mut overlays, &gen3).unwrap_err();
        assert_eq!(err.code, RejectionCode::Stale);
    }
}
