//! What `zeno.pane.describe`, `zeno.pane.get` and `zeno.pane.items` find in a test's pane.

use std::collections::BTreeMap;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use zeno_verbs::Reason;

use crate::host::{Json, JsonMap};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PaneType {
    pub description: JsonMap,
    pub fields: JsonMap,
    pub revision: Option<String>,
    /// The items of each list, by the list's id.
    #[serde(deserialize_with = "lists")]
    pub items: BTreeMap<String, Vec<Json>>,
}

/// Lists by their ids. Lua's empty table is an empty list.
fn lists<'de, D: Deserializer<'de>>(given: D) -> Result<BTreeMap<String, Vec<Json>>, D::Error> {
    let list = |(id, items)| match items {
        Json::Object(empty) if empty.is_empty() => Ok((id, Vec::new())),
        items => Ok((id, serde_json::from_value(items).map_err(D::Error::custom)?)),
    };
    BTreeMap::<String, Json>::deserialize(given)?.into_iter().map(list).collect()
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

    pub(super) fn items(&self, asked: &zeno_api::ListPaneItems) -> Result<Json, Reason> {
        let (list, items) = match &asked.list {
            Some(list) => self.items.get_key_value(list),
            None if self.items.len() == 1 => self.items.first_key_value(),
            None => None,
        }
        .ok_or(Reason::Invalid)?;
        let first = usize::try_from(asked.from).unwrap_or(usize::MAX).saturating_sub(1);
        let count = if asked.limit == 0 { 100 } else { asked.limit.min(512) };
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        let page: Vec<&Json> = items.iter().skip(first).take(count).collect();
        Ok(json!({
            "list": list, "from": first.min(items.len()) + 1, "items": page,
            "matching": items.len(), "total": items.len(), "filter": "", "loading": false,
        }))
    }
}
