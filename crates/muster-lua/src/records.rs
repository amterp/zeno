use muster_api as api;
use serde::Serialize;

use crate::host::{Activity, Busy, Json, JsonMap, Turn, Unread, Wait};

#[derive(Clone, Debug, PartialEq)]
pub struct Pane {
    pub record: api::Pane,
    pub owned: bool,
    pub machine: String,
    pub legacy: LegacyPane,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LegacyPane {
    pub activity: Activity,
    pub work_since_ms: Option<u64>,
    pub block_since_ms: Option<u64>,
    pub rest_since_ms: Option<u64>,
    pub unread: Option<Unread>,
    pub maker_busy: Busy,
    pub helpers: Vec<String>,
    pub last_post_ms: Option<u64>,
    pub asked_since_post: bool,
    #[serde(skip)]
    pub facts: JsonMap,
    #[serde(skip)]
    pub turn: Turn,
    #[serde(skip)]
    pub wait: Option<Wait>,
    #[serde(skip)]
    pub orphan_called: Option<String>,
}

impl Default for LegacyPane {
    fn default() -> Self {
        Self {
            activity: Activity::Unknown,
            work_since_ms: None,
            block_since_ms: None,
            rest_since_ms: None,
            unread: None,
            maker_busy: Busy::Unknown,
            helpers: Vec::new(),
            last_post_ms: None,
            asked_since_post: false,
            facts: JsonMap::new(),
            turn: Turn::default(),
            wait: None,
            orphan_called: None,
        }
    }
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
        fields.insert("machine".into(), self.machine.clone().into());
        let mut legacy = serde_json::to_value(&self.legacy).expect("legacy pane fields serialize");
        fields.append(legacy.as_object_mut().expect("legacy pane fields are a JSON object"));
        if let Some(facts) = fields.get_mut("facts").and_then(Json::as_object_mut) {
            facts.extend(self.legacy.facts.clone());
            if self.owned {
                if self.record.compacting_itself {
                    facts.insert("compacting".into(), true.into());
                } else {
                    facts.remove("compacting");
                }
            }
        }
        if self.legacy.turn.serial != 0 || self.legacy.turn.typed_by.is_some() {
            let turn = fields.get_mut("turn").expect("pane declares a turn");
            if turn.is_null() {
                *turn = Json::Object(JsonMap::new());
            }
            turn["serial"] = self.legacy.turn.serial.into();
            turn["typed_by"] = serde_json::json!(&self.legacy.turn.typed_by);
        }
        if fields["wait"].is_null()
            && let Some(wait) = &self.legacy.wait
        {
            fields.insert("wait".into(), serde_json::json!(wait));
        }
        if let Some(called) = &self.legacy.orphan_called
            && let Some(orphan) = fields.get_mut("orphan").and_then(Json::as_object_mut)
        {
            orphan.insert("called".into(), called.clone().into());
        }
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
