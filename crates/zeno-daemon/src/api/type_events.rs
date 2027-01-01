//! What the types of panes tell of, on this daemon and on those linked to it.

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use zeno_api as api;
use zeno_core::diagnostics::poison;
use zeno_lua::host::{Kind, Observation, Subject};

use super::hub::Api;
use crate::clock;

/// Hands `event` to whoever waits for it on this daemon and to the plugins that listen. `owned`
/// says that its pane is on this daemon.
pub(crate) fn tell(hub: &Api, event: &api::PaneTypeEvent, owned: bool) {
    hub.type_waits.wake(&event.pane, &Woken::Told(event.clone()));
    tell_plugins(hub, event, owned);
}

fn tell_plugins(hub: &Api, event: &api::PaneTypeEvent, owned: bool) {
    use api::pane_type_event::What;

    let Some(feed) = hub.plugin_feed().filter(|feed| feed.wants(Kind::PaneTypeEvent)) else {
        return;
    };
    let about = Subject::Pane(event.pane.clone());
    let observation = Observation::new(Kind::PaneTypeEvent, about, clock::now_ms())
        .with("revision", event.revision.as_str());
    let observation = match &event.what {
        Some(What::Event(told)) => observation
            .with("event", told.name.as_str())
            .with("value", told.value.clone().unwrap_or_default()),
        Some(What::Field(field)) => observation.with("field", field.as_str()),
        None => return,
    };
    feed.push(Observation { owned, ..observation });
}

/// Those who wait for something to happen in a pane. Waking them only queues, so it is done with
/// the session's lock or the linked machines' held.
#[derive(Debug, Default)]
pub(crate) struct Waits(Mutex<Waiting>);

#[derive(Debug, Default)]
struct Waiting {
    last_id: u64,
    open: Vec<(u64, String, Sender<Woken>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Woken {
    Told(api::PaneTypeEvent),
    Closed,
    /// What this daemon knows of the pane's machine changed: the link is back, and what happened
    /// meanwhile was not told of, or the machine is no longer read.
    LookAgain,
}

/// One wait, which ends when this is dropped.
#[derive(Debug)]
pub(crate) struct Wait<'a> {
    waits: &'a Waits,
    id: u64,
    woken: Receiver<Woken>,
}

impl Waits {
    /// Hears everything about `pane` from here on.
    pub(crate) fn on(&self, pane: &str) -> Wait<'_> {
        let (sender, woken) = channel();
        let mut waiting = poison::lock(&self.0, "daemon.api.type_waits");
        waiting.last_id += 1;
        let id = waiting.last_id;
        waiting.open.push((id, pane.to_string(), sender));
        Wait { waits: self, id, woken }
    }

    pub(crate) fn closed(&self, pane: &str) {
        self.wake(pane, &Woken::Closed);
    }

    pub(crate) fn look_again(&self, pane: &str) {
        self.wake(pane, &Woken::LookAgain);
    }

    fn wake(&self, pane: &str, with: &Woken) {
        let waiting = poison::lock(&self.0, "daemon.api.type_waits");
        for (_, _, sender) in waiting.open.iter().filter(|(_, about, _)| about == pane) {
            // One that has just stopped listening is about to be dropped.
            let _ = sender.send(with.clone());
        }
    }
}

impl Wait<'_> {
    /// The next thing about the pane, or none by `deadline`.
    pub(crate) fn woken(&self, deadline: Instant) -> Option<Woken> {
        self.woken.recv_timeout(deadline.saturating_duration_since(clock::machine_now())).ok()
    }
}

impl Drop for Wait<'_> {
    fn drop(&mut self) {
        let mut waiting = poison::lock(&self.waits.0, "daemon.api.type_waits");
        waiting.open.retain(|(id, _, _)| *id != self.id);
    }
}

/// How many things happened in the pane after `other` and up to `revision`, or 0 when `revision` is
/// no later. None when its daemon started again in between, which nothing puts in order.
pub(crate) fn steps_after(revision: &str, other: &str) -> Option<u64> {
    let read = |revision: &str| {
        let (start, number) = revision.split_once('.')?;
        Some((start.to_string(), number.parse::<u64>().ok()?))
    };
    let ((start, number), (other_start, other_number)) = (read(revision)?, read(other)?);
    (start == other_start).then_some(number.saturating_sub(other_number))
}

/// The event's name, or the name of the field that changed.
pub(crate) fn name_of(event: &api::PaneTypeEvent) -> Option<&str> {
    use api::pane_type_event::What;
    Some(match event.what.as_ref()? {
        What::Event(event) => &event.name,
        What::Field(field) => field,
    })
}
