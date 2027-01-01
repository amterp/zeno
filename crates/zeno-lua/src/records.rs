use serde::Serialize;
use zeno_api as api;

use crate::host::{Json, JsonMap};
use crate::workspace::PaneFloat;

#[derive(Clone, Debug, PartialEq)]
pub struct Pane {
    pub record: api::Pane,
    pub owned: bool,
    pub machine: String,
    pub floating: Option<PaneFloat>,
}

impl Pane {
    pub(crate) fn state_word(&self) -> String {
        self.record.state().as_str_name().trim_start_matches("PANE_STATE_").to_ascii_lowercase()
    }

    pub fn named(&self, name: &str) -> bool {
        self.record.pane == name || self.record.callsign.as_deref() == Some(name)
    }

    pub(crate) fn json(&self) -> Json {
        let mut value = api::json::message_json("zeno.api.Pane", &self.record);
        let fields = value.as_object_mut().expect("a pane is a JSON object");
        fields.insert("owned".into(), self.owned.into());
        drop_empty_directory(fields);
        if let Some(api::pane::Body::Canvas(canvas)) = &self.record.body
            && *canvas == api::Canvas::default()
        {
            fields.remove("canvas");
        }
        if let Some(floating) = &self.floating {
            fields.insert(
                "floating".into(),
                serde_json::to_value(floating).expect("pane float serializes"),
            );
        }
        value
    }
}

/// Takes an empty `directory` out of a pane's `fields`, so that Lua reads nil for a pane that has
/// none. The API says an empty string, which is true in Lua: `pane.directory or "~"` would keep it.
pub(crate) fn drop_empty_directory(fields: &mut JsonMap) {
    if fields.get("directory").and_then(Json::as_str) == Some("") {
        fields.remove("directory");
    }
}

/// A closed pane that can still be reopened.
#[derive(Clone, Debug, PartialEq)]
pub struct ClosedPane {
    pub record: api::ReopenablePane,
    pub owned: bool,
}

impl ClosedPane {
    pub(crate) fn json(&self) -> Json {
        let mut value = api::json::message_json("zeno.api.ReopenablePane", &self.record);
        let fields = value.as_object_mut().expect("a closed pane is a JSON object");
        fields.insert("owned".into(), self.owned.into());
        drop_empty_directory(fields);
        value
    }
}

/// What is known of a closed `pane` from its record alone.
pub fn reopenable(
    pane: &api::Pane,
    closed_at_ms: Option<u64>,
    reopen_until_ms: Option<u64>,
) -> api::ReopenablePane {
    api::ReopenablePane {
        pane: pane.pane.clone(),
        harness: pane.harness.clone(),
        directory: pane.directory.clone(),
        callsign: pane.callsign.clone(),
        name: pane.name.clone(),
        closed_at_ms,
        reopen_until_ms,
        parent: pane.parent.clone(),
        closed_with_parent: false,
        source: pane.source.clone(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub record: api::Group,
    pub owned: bool,
}

impl Group {
    pub(crate) fn json(&self) -> Json {
        let mut value = api::json::message_json("zeno.api.Group", &self.record);
        value["owned"] = self.owned.into();
        value
    }
}

impl Serialize for Pane {
    fn serialize<S: serde::Serializer>(&self, into: S) -> Result<S::Ok, S::Error> {
        self.json().serialize(into)
    }
}

impl Serialize for Group {
    fn serialize<S: serde::Serializer>(&self, into: S) -> Result<S::Ok, S::Error> {
        self.json().serialize(into)
    }
}
