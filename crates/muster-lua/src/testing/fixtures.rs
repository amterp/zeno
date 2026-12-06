use serde::{Deserialize, Serialize};

use crate::host::{
    Activity, Busy, Can, Episode, Group, Json, JsonMap, LegacyPane, Machine, Orphan, Pane,
    PaneState, Pending, Person, StateSource, Turn, Unread, UnreadInput, Wait, Work, World,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)]
pub struct FixturePane {
    pub id: String,
    #[serde(with = "optional_word")]
    pub callsign: String,
    #[serde(with = "optional_word")]
    pub name: String,
    pub title: String,
    pub directory: String,
    pub machine: String,
    pub source_instance: u64,
    pub reopened_after: Option<u64>,
    /// False for a pane mirrored from a linked daemon.
    pub owned: bool,
    pub harness: Option<String>,
    pub session: Option<String>,
    pub state: PaneState,
    pub state_source: StateSource,
    #[serde(flatten)]
    pub kind_fields: JsonMap,
    pub state_since_ms: Option<u64>,
    pub last_input_at_ms: Option<u64>,
    pub activity: Activity,
    pub last_state: Option<PaneState>,
    pub in_reach: Option<bool>,
    pub compacting_itself: bool,
    pub rest: Option<Episode>,
    pub block: Option<Episode>,
    pub work: Option<Work>,
    pub unread_input: Option<UnreadInput>,
    pub work_since_ms: Option<u64>,
    pub block_since_ms: Option<u64>,
    pub wait: Option<Wait>,
    pub orphan: Option<Orphan>,
    /// The context generation: raised whenever the agent's context starts over.
    pub context_generation: u64,
    pub rest_since_ms: Option<u64>,
    /// What the agent has said about itself. A key is absent until the agent has said it.
    pub facts: JsonMap,
    pub can: Can,
    pub pending: Vec<Pending>,
    #[serde(with = "optional_turn")]
    pub turn: Turn,
    pub unread: Option<Unread>,
    pub maker: Option<String>,
    pub maker_busy: Busy,
    pub helpers: Vec<String>,
    pub quiet: bool,
    pub hidden: bool,
    pub last_post_ms: Option<u64>,
    pub asked_since_post: bool,
}

mod optional_word {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(word: &str, into: S) -> Result<S::Ok, S::Error> {
        (!word.is_empty()).then_some(word).serialize(into)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<String, D::Error> {
        Option::<String>::deserialize(from).map(Option::unwrap_or_default)
    }
}

impl Default for FixturePane {
    fn default() -> FixturePane {
        FixturePane {
            id: String::new(),
            callsign: String::new(),
            name: String::new(),
            title: String::new(),
            directory: String::new(),
            machine: String::new(),
            source_instance: 1,
            reopened_after: None,
            owned: true,
            harness: None,
            session: None,
            state: PaneState::Unknown,
            state_source: StateSource::Process,
            kind_fields: JsonMap::from_iter([("kind".to_string(), Json::Null)]),
            state_since_ms: None,
            last_input_at_ms: None,
            activity: Activity::Unknown,
            last_state: None,
            in_reach: None,
            compacting_itself: false,
            rest: None,
            block: None,
            work: None,
            unread_input: None,
            work_since_ms: None,
            block_since_ms: None,
            wait: None,
            orphan: None,
            context_generation: 0,
            rest_since_ms: None,
            facts: JsonMap::new(),
            can: Can::default(),
            pending: Vec::new(),
            turn: Turn::default(),
            unread: None,
            maker: None,
            maker_busy: Busy::Unknown,
            helpers: Vec::new(),
            quiet: false,
            hidden: false,
            last_post_ms: None,
            asked_since_post: false,
        }
    }
}

impl Turn {
    fn is_absent(&self) -> bool {
        self.number.is_none() && self.serial == 0 && self.typed_by.is_none()
    }
}

mod optional_turn {
    use crate::host::Turn;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(turn: &Turn, into: S) -> Result<S::Ok, S::Error> {
        (!turn.is_absent()).then_some(turn).serialize(into)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Turn, D::Error> {
        Option::<Turn>::deserialize(from).map(Option::unwrap_or_default)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FixtureGroup {
    pub group: String,
    pub home: GroupHome,
    pub owned: bool,
    pub paused: bool,
    pub policy: JsonMap,
    #[serde(with = "member_names")]
    pub members: Vec<Member>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupHome {
    pub daemon: String,
    pub machine: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Member {
    pub name: String,
    pub pane: Option<String>,
}

mod member_names {
    use super::Member;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(members: &[Member], into: S) -> Result<S::Ok, S::Error> {
        into.collect_seq(members.iter().map(|member| &member.name))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<Member>, D::Error> {
        let names = Vec::<String>::deserialize(from)?;
        Ok(names.into_iter().map(|name| Member { name, pane: None }).collect())
    }
}

impl FixturePane {
    pub fn project(&self) -> Result<Pane, String> {
        let mut fields = serde_json::to_value(self).map_err(|error| error.to_string())?;
        fields["pane"] = self.id.clone().into();
        fields["source"] =
            serde_json::json!({"daemon": self.machine, "instance": self.source_instance});
        let mut facts = self.facts.clone();
        let mut legacy_facts = JsonMap::new();
        for key in [
            "compacting",
            "idle_since_ms",
            "lifecycle_revision",
            "wait_noticed",
            "wait_ran_out",
            "wait_limit_ms",
            "maker_told",
        ] {
            if let Some(value) = facts.remove(key) {
                legacy_facts.insert(key.into(), value);
            }
        }
        if let Some(compacting) = legacy_facts.get("compacting") {
            fields["compacting_itself"] = compacting.clone();
        }
        if fields["unread_input"].is_null()
            && let Some(unread) = &self.unread
        {
            fields["unread_input"] = serde_json::json!(unread);
        }
        if self.turn.number.is_none() {
            fields["turn"] = Json::Null;
        }
        let schema = super::project::descriptor("muster.api.Facts");
        let mut other =
            facts.remove("other").and_then(|v| v.as_object().cloned()).unwrap_or_default();
        facts.retain(|key, value| {
            if schema.get_field_by_name(key).is_some() {
                return true;
            }
            let word = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
            other.insert(key.clone(), word.into());
            false
        });
        facts.insert("other".into(), Json::Object(other));
        fields["facts"] = Json::Object(facts);
        let record = super::project::project("muster.api.Pane", &fields)?;
        let legacy = LegacyPane {
            activity: self.activity,
            work_since_ms: self.work_since_ms,
            block_since_ms: self.block_since_ms,
            rest_since_ms: self.rest_since_ms,
            unread: self.unread.clone(),
            maker_busy: self.maker_busy,
            helpers: self.helpers.clone(),
            last_post_ms: self.last_post_ms,
            asked_since_post: self.asked_since_post,
            facts: legacy_facts,
            turn: self.turn.clone(),
            wait: self.wait.clone(),
            orphan_called: self.orphan.as_ref().and_then(|orphan| orphan.called.clone()),
        };
        Ok(Pane { record, owned: self.owned, machine: self.machine.clone(), legacy })
    }

    fn named(&self, name: &str) -> bool {
        self.id == name || self.callsign == name
    }
}

impl FixtureGroup {
    pub fn project(&self) -> Result<Group, String> {
        let fields = serde_json::to_value(self).map_err(|error| error.to_string())?;
        let record = super::project::project("muster.api.Group", &fields)?;
        Ok(Group { record, owned: self.owned })
    }
}

#[derive(Debug, Default)]
pub struct FixtureWorld {
    pub panes: Vec<FixturePane>,
    pub closed: Vec<String>,
    pub groups: Vec<FixtureGroup>,
    pub machine: Machine,
    pub person: Person,
}

impl FixtureWorld {
    pub fn pane(&self, reference: &str) -> Option<&FixturePane> {
        if let Some((name, machine)) = muster_msg::split_machine(reference) {
            return self
                .panes
                .iter()
                .find(|pane| !pane.owned && pane.machine == machine && pane.named(name));
        }
        let named = |name: &str| self.panes.iter().find(|pane| pane.named(name));
        named(reference).or_else(|| {
            self.groups
                .iter()
                .flat_map(|group| &group.members)
                .filter(|member| member.name == reference)
                .find_map(|member| named(member.pane.as_deref()?))
        })
    }

    pub(super) fn project(&self) -> World {
        World {
            panes: self
                .panes
                .iter()
                .map(|pane| pane.project().expect("valid fixture pane"))
                .collect(),
            groups: self
                .groups
                .iter()
                .map(|group| group.project().expect("valid fixture group"))
                .collect(),
            participants: self
                .groups
                .iter()
                .flat_map(|group| &group.members)
                .filter_map(|member| Some((member.name.clone(), member.pane.clone()?)))
                .collect(),
            closed: self.closed.clone(),
            machine: self.machine.clone(),
            person: self.person.clone(),
            ..World::default()
        }
    }
}
