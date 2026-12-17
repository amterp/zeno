//! Each topic's part of a snapshot.
//!
//! A topic's content is two things: filling its part of the snapshot and joining its feed while
//! holding the lock its events are published under, and a call to [`super::Api::publish`]
//! wherever what it describes changes, under that same lock. `hub.rs` says why the two have to
//! share a lock. Every part published under one lock is filled in one acquisition of it, so a
//! snapshot never holds two of them from different moments: the human's place in a group and
//! what waits for them there are both under the messages lock, and agree.

use std::collections::BTreeSet;

use proto::event::Event as Payload;
use zeno_api as api;
use zeno_daemon_proto as proto;

use super::hub::{Feed, Joining, Reach};
use crate::session::{Session, Shared};

/// The parts published under the session's lock, which `session` holds.
pub(super) fn join_under_session(
    session: &Session,
    shared: &Shared,
    joining: &Joining,
    reach: Reach,
    topics: &BTreeSet<api::Topic>,
    snapshot: &mut api::Snapshot,
) {
    if topics.contains(&api::Topic::Attention) {
        let (asking, presence) = session.attention_now();
        let attention = snapshot.attention.get_or_insert_default();
        attention.asking = asking.iter().map(asking_of).collect();
        attention.presence = Some(presence_of(&presence));
        shared.api.join(joining, api::Topic::Attention);
    }
    if topics.contains(&api::Topic::Panes) {
        snapshot.panes = session.api_panes();
        snapshot.reopenable_panes = Some(session.api_reopenable_panes());
        if reach == Reach::OwnOnly {
            snapshot.recent_pane_closes = session.api_pane_closes();
        }
        shared.api.join(joining, api::Topic::Panes);
    }
    if topics.contains(&api::Topic::Workspace) {
        snapshot.workspace =
            session.workspace().map(|kept| Box::new(super::workspace::snapshot(kept)));
        shared.api.join(joining, api::Topic::Workspace);
    }
}

/// The parts published under the messages lock, in one acquisition of it, for a connection that
/// hears `reach`. Another machine's daemon hears the groups alone, never where the human has read.
pub(super) fn join_under_messages(
    shared: &Shared,
    joining: &Joining,
    reach: Reach,
    topics: &BTreeSet<api::Topic>,
    snapshot: &mut api::Snapshot,
) {
    let hears = |topic| topics.contains(&topic);
    if !hears(api::Topic::Messages) && !hears(api::Topic::Attention) && !hears(api::Topic::Places) {
        return;
    }
    let mut messages = shared.messages();
    let published = messages.published();
    if reach == Reach::OwnOnly {
        snapshot.groups = published.own_groups();
        snapshot.plugin_holdings = published.plugin_holdings();
        shared.api.join(joining, api::Topic::Messages);
        return;
    }
    if hears(api::Topic::Attention) {
        snapshot.attention.get_or_insert_default().unread = published.waiting();
    }
    if hears(api::Topic::Messages) {
        snapshot.groups = published.groups();
        shared.api.join(joining, api::Topic::Messages);
        shared.api.linked.join_groups(&shared.api, joining, snapshot);
    }
    if hears(api::Topic::Places) {
        snapshot.places = published.places();
        shared.api.join(joining, api::Topic::Places);
    }
    shared.api.join(joining, Feed::Unread);
}

/// The attention topic's event for what the session just emitted, when it is one.
pub(crate) fn attention_event(payload: &Payload) -> Option<api::event::Event> {
    match payload {
        Payload::Asking(asking) => Some(api::event::Event::Asking(asking_of(asking))),
        Payload::Presence(presence) => Some(api::event::Event::Presence(presence_of(presence))),
        Payload::Shown(shown) => Some(api::event::Event::Shown(shown_of(shown))),
        _ => None,
    }
}

fn asking_of(asking: &proto::Asking) -> api::Asking {
    let ask = match asking.ask() {
        proto::Ask::Blocked => api::Ask::Blocked,
        proto::Ask::Stuck => api::Ask::Stuck,
        proto::Ask::Unspecified => api::Ask::Unspecified,
    };
    api::Asking {
        pane: asking.pane.clone(),
        ask: ask.into(),
        unheard_helper: asking.unheard_helper,
    }
}

fn presence_of(presence: &proto::Presence) -> api::Presence {
    api::Presence {
        attended: presence.attended,
        known: presence.known,
        in_front: presence.in_front,
        last_input_at_ms: presence.last_input_at_ms,
    }
}

fn shown_of(shown: &proto::Shown) -> api::Shown {
    let about = shown.about.as_ref().map(|about| match about {
        proto::shown::About::Pane(pane) => api::shown::About::Pane(pane.clone()),
        proto::shown::About::Group(group) => api::shown::About::Group(group.clone()),
    });
    let shown_as = match shown.shown_as() {
        proto::ShownAs::Banner => api::ShownAs::Banner,
        proto::ShownAs::Notification => api::ShownAs::Notification,
        proto::ShownAs::Unspecified => api::ShownAs::Unspecified,
    };
    api::Shown { about, shown_as: shown_as.into(), why: shown.why.clone() }
}
