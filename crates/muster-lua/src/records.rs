use muster_api as api;
use serde::Serialize;

use crate::host::Json;

#[derive(Clone, Debug, PartialEq)]
pub struct Pane {
    pub record: api::Pane,
    pub owned: bool,
    pub machine: String,
}

impl Pane {
    pub(crate) fn state_word(&self) -> String {
        self.record.state().as_str_name().trim_start_matches("PANE_STATE_").to_ascii_lowercase()
    }

    pub fn named(&self, name: &str) -> bool {
        self.record.pane == name || self.record.callsign.as_deref() == Some(name)
    }

    pub(crate) fn json(&self) -> Json {
        let mut value = api::json::message_json("muster.api.Pane", &self.record);
        let fields = value.as_object_mut().expect("a pane is a JSON object");
        fields.insert("owned".into(), self.owned.into());
        fields.insert("id".into(), self.record.pane.clone().into());
        value
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub record: api::Group,
    pub owned: bool,
}

impl Group {
    pub(crate) fn json(&self) -> Json {
        let mut value = api::json::message_json("muster.api.Group", &self.record);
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
