use std::sync::Arc;

use serde::{Deserialize, Serialize};
use zeno_api as api;
use zeno_core::mirror::ProgramStatuses;
use zeno_core::pane_type::{Content, PaneType};

use crate::host::{
    Activity, Busy, Can, ClosedPane, Crash, Episode, Group, Json, JsonMap, Machine, Orphan, Pane,
    PaneState, Pending, Person, StateSource, Turn, Unread, UnreadInput, Wait, Work, World,
};
use crate::workspace::{PaneFloat, Workspace};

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
    #[serde(with = "optional_word")]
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
    pub program_status: Json,
    pub trust_osc_7501: bool,
    #[serde(flatten)]
    pub body_fields: JsonMap,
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
    pub crash: Option<Crash>,
    pub asks: Option<Asks>,
    pub orphan: Option<Orphan>,
    /// The context generation: raised whenever the agent's context starts over.
    pub context_generation: u64,
    pub rest_since_ms: Option<u64>,
    /// What the agent has said about itself. A key is absent until the agent has said it.
    pub facts: JsonMap,
    /// What the pane's harness lets Zeno do. A pane with no harness has none, as live.
    pub can: Option<Can>,
    pub pending: Vec<Pending>,
    #[serde(with = "optional_turn")]
    pub turn: Turn,
    pub unread: Option<Unread>,
    pub parent: Option<String>,
    pub parent_busy: Busy,
    pub helpers: Vec<String>,
    pub quiet: bool,
    pub hidden: bool,
    pub last_post_ms: Option<u64>,
    pub asked_since_post: bool,
    #[serde(default)]
    pub floating: Option<PaneFloat>,
    pub tags: Vec<Tag>,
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
            program_status: Json::Array(Vec::new()),
            trust_osc_7501: false,
            body_fields: ["type", "type_source", "content", "rows", "canvas", "conversation"]
                .into_iter()
                .map(|name| (name.to_string(), Json::Null))
                .collect(),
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
            crash: None,
            asks: None,
            orphan: None,
            context_generation: 0,
            rest_since_ms: None,
            facts: JsonMap::new(),
            can: None,
            pending: Vec::new(),
            turn: Turn::default(),
            unread: None,
            parent: None,
            parent_busy: Busy::Unknown,
            helpers: Vec::new(),
            quiet: false,
            hidden: false,
            last_post_ms: None,
            asked_since_post: false,
            floating: None,
            tags: Vec::new(),
        }
    }
}

/// What a fixture pane's type asks the person.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asks {
    pub r#type: String,
    pub title: String,
    pub since_ms: u64,
}

/// A tag on a fixture pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub plugin: String,
    pub name: String,
}

impl Turn {
    fn is_absent(&self) -> bool {
        self.number.is_none() && self.since_ms.is_none() && self.by.is_none()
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
        if fields["unread_input"].is_null()
            && let Some(unread) = &self.unread
        {
            fields["unread_input"] = serde_json::json!(unread);
        }
        let schema = super::project::descriptor("zeno.api.Facts");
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
        fill_body(&mut fields);
        fields["can"] = serde_json::to_value(self.harness_can()).map_err(|e| e.to_string())?;
        let mut record: api::Pane = super::project::project("zeno.api.Pane", &fields)?;
        self.project_display(&mut record);
        Ok(Pane {
            record,
            owned: self.owned,
            machine: self.machine.clone(),
            floating: self.floating.clone(),
        })
    }

    fn project_display(&self, pane: &mut api::Pane) {
        for report in &mut pane.program_status {
            if report.source() == api::StateSource::Unspecified {
                report.source = api::StateSource::Osc7501.into();
            }
        }
        if pane.asks.is_some() {
            pane.set_display_state(api::DisplayState::Blocked);
            pane.display_state_source = pane.state_source;
            return;
        }
        let report = ProgramStatuses::select(
            &pane.program_status,
            pane.harness.is_some(),
            self.trust_osc_7501
                && pane.state_source() == api::StateSource::Process
                && pane.state() != api::PaneState::Stuck,
            |report| (&report.id, program_state(report.state()).0, report.since_ms),
        );
        if let Some(report) = report {
            pane.display_state = program_state(report.state()).1.into();
            pane.display_state_source = report.source;
            pane.display_program_status_id = Some(report.id.clone());
        } else {
            // The API uses the same numbers for pane and display states.
            pane.display_state = pane.state;
            pane.display_state_source = pane.state_source;
        }
    }

    /// What a daemon would say the pane can do: nothing at all without a harness, whatever the
    /// test gave, and all false with one where the test gave nothing.
    pub fn harness_can(&self) -> Option<Can> {
        self.harness.as_ref().map(|_| self.can.clone().unwrap_or_default())
    }

    fn named(&self, name: &str) -> bool {
        self.id == name || self.callsign == name
    }
}

/// Says what the pane holds and its type where the test did not, as a daemon would. A pane the
/// test says nothing of is a terminal.
fn fill_body(fields: &mut Json) {
    const BODIES: [(&str, Content); 4] = [
        ("conversation", Content::Conversation),
        ("canvas", Content::Web),
        ("rows", Content::Rows),
        ("terminal", Content::Shell),
    ];
    let given = |name: &str| fields.get(name).is_some_and(|value| !value.is_null());
    let body = match fields["content"].as_str() {
        Some(word) => BODIES.into_iter().find(|(_, content)| content.as_str() == word),
        None => BODIES.into_iter().find(|(name, _)| given(name)).or(Some(BODIES[3])),
    };
    let Some((name, content)) = body else { return };
    let (has_body, has_type) = (given(name), given("type"));
    fields["content"] = content.as_str().into();
    if !has_body {
        fields[name] = serde_json::json!({});
    }
    if !has_type && let Some(PaneType { name, source }) = content.builtin_type() {
        fields["type"] = name.into();
        fields["type_source"] = source.into();
    }
}

fn program_state(state: api::program_status::State) -> (&'static str, api::DisplayState) {
    use api::DisplayState;
    use api::program_status::State;
    match state {
        State::Unspecified => ("", DisplayState::Unspecified),
        State::Idle => ("idle", DisplayState::Idle),
        State::Working => ("working", DisplayState::Working),
        State::Done => ("done", DisplayState::Done),
        State::Blocked => ("blocked", DisplayState::Blocked),
        State::Error => ("error", DisplayState::Error),
    }
}

impl FixtureGroup {
    pub fn project(&self) -> Result<Group, String> {
        let fields = serde_json::to_value(self).map_err(|error| error.to_string())?;
        let record = super::project::project("zeno.api.Group", &fields)?;
        Ok(Group { record, owned: self.owned })
    }
}

#[derive(Debug, Default)]
pub struct FixtureWorld {
    pub panes: Vec<FixturePane>,
    pub closed: Vec<ClosedPane>,
    pub groups: Vec<FixtureGroup>,
    pub machine: Machine,
    pub person: Person,
    pub workspace: Workspace,
}

impl FixtureWorld {
    pub fn pane(&self, reference: &str) -> Option<&FixturePane> {
        if let Some((name, machine)) = zeno_msg::split_machine(reference) {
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

    pub(super) fn closed(&self, id: &str) -> Option<&ClosedPane> {
        self.closed.iter().find(|closed| closed.record.pane == id)
    }

    /// Moves the open pane at `index` among the closed ones, reopenable for an hour.
    pub fn close(&mut self, index: usize, at_ms: u64) -> Result<FixturePane, String> {
        let pane = self.panes.remove(index);
        let Pane { record, owned, .. } = pane.project()?;
        let record = crate::host::reopenable(&record, Some(at_ms), Some(at_ms + 3_600_000));
        self.closed.push(ClosedPane { record, owned });
        Ok(pane)
    }

    pub fn forget_closed(&mut self, id: &str) {
        self.closed.retain(|closed| closed.record.pane != id);
    }

    pub(super) fn project(&self) -> World {
        World {
            panes: self
                .panes
                .iter()
                .map(|pane| Arc::new(pane.project().expect("valid fixture pane")))
                .collect(),
            groups: self
                .groups
                .iter()
                .map(|group| Arc::new(group.project().expect("valid fixture group")))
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
            workspace: self.workspace.clone(),
            ..World::default()
        }
    }
}
