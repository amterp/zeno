//! What `zeno.pane.describe` and `zeno.pane.get` find in a test's pane.

use serde::{Deserialize, Serialize};
use serde_json::json;
use zeno_verbs::Reason;

use crate::host::{Json, JsonMap};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PaneType {
    pub description: JsonMap,
    pub fields: JsonMap,
    pub revision: Option<String>,
}

impl PaneType {
    pub(super) fn described(self, pane: &str) -> Json {
        let mut described = json!({
            "pane": pane, "args": [], "fields": [], "methods": [], "events": [], "keys": [],
        });
        for (name, value) in self.description {
            described[name] = value;
        }
        described
    }

    pub(super) fn read(mut self, field: Option<&str>) -> Result<Json, Reason> {
        if let Some(field) = field {
            if !self.fields.contains_key(field) {
                return Err(Reason::Invalid);
            }
            self.fields.retain(|name, _| name == field);
        }
        Ok(json!({ "fields": self.fields, "revision": self.revision }))
    }
}
