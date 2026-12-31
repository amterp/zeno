//! What the types of panes tell of, on this daemon and on those linked to it.

use zeno_api as api;
use zeno_lua::host::{Kind, Observation, Subject};

use super::hub::Api;

/// Hands `event` to the plugins that listen for it. `owned` says that its pane is on this daemon.
pub(crate) fn tell_plugins(hub: &Api, event: &api::PaneTypeEvent, owned: bool) {
    use api::pane_type_event::What;

    let Some(feed) = hub.plugin_feed().filter(|feed| feed.wants(Kind::PaneTypeEvent)) else {
        return;
    };
    let about = Subject::Pane(event.pane.clone());
    let observation = Observation::new(Kind::PaneTypeEvent, about, crate::clock::now_ms())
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
