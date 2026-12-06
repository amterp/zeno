//! What the runtime asks of whatever it runs inside, a daemon or a test, and the values that
//! cross that line (`docs/lua-plugins.md`, section 4.2; `docs/contracts.md`, sections 4, 5.2, 5.3
//! and 5.4).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use muster_verbs::{Ending, EpisodeFacts, Expect, PaneFacts, Reason, Scalar, Unless, Verb, asked};
use serde::{Deserialize, Serialize};

use crate::store::{StoreError, Stored};

pub type Json = serde_json::Value;
pub type JsonMap = serde_json::Map<String, Json>;

/// A plugin's name, which is its id everywhere: `[a-z][a-z0-9_]{0,31}`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PluginId(String);

impl PluginId {
    /// The id of the plugin made from the `init.lua` beside `config.toml`.
    pub const USER: &'static str = "user";

    pub fn new(name: &str) -> Result<PluginId, String> {
        let mut characters = name.chars();
        let starts_right = characters.next().is_some_and(|first| first.is_ascii_lowercase());
        let rest_is_right =
            characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if starts_right && rest_is_right && name.len() <= 32 {
            Ok(PluginId(name.to_string()))
        } else {
            Err(format!(
                "`{name}` is not a plugin name: a name starts with a lowercase letter and holds \
                 at most 32 lowercase letters, digits and underscores"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PluginId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Everything the runtime asks of whatever it runs inside: a daemon, or a test.
///
/// Every method returns at once. None may call back into the runtime, and none may wait on a
/// lock another thread holds for long: a handler's wall-time budget cannot interrupt native code.
pub trait Host: Send {
    /// The panes, groups and machines as they stand. Called at most once per handler, when the
    /// handler first reads.
    fn world(&self) -> World;
    /// What each group member holds unread. Asked for only when a handler reads it.
    fn holding(&self) -> Vec<Holding>;
    /// Whether a participant is busy, as far as is known now.
    fn busy(&self, participant: &str) -> Busy;
    /// Calls a verb under an operation's name, which belongs to this plugin alone, and returns
    /// at once with how the call stands (`docs/contracts.md`, sections 4.4 and 5.4). A try it
    /// begins ends once, as an `intent.ended` observation carrying its submission. A call while
    /// a try is in flight, or after the operation acted or may have, begins none.
    fn call(&self, plugin: &PluginId, operation: &str, intent: Intent) -> Called;
    /// Takes back what the operation has queued and not typed. It has no ending of its own: the
    /// try it was aimed at ends once, as it really ended.
    fn cancel(&self, plugin: &PluginId, operation: &str);
    /// How the binding under an operation's name stands, read without submitting anything. None
    /// when the name is bound to nothing.
    fn read(&self, plugin: &PluginId, operation: &str) -> Option<Bound>;
    /// Ends the plugin's use of a name: a cancel, as above, and the name is free at once, so the
    /// next call under it begins a new use. Returns once the name is free.
    fn forget(&self, plugin: &PluginId, operation: &str);
    /// Queues a record, an event or a decoration and returns at once. Returns the cap it broke,
    /// if it broke one.
    fn publish(&self, plugin: &PluginId, publication: Publication) -> Result<(), Refused>;
    fn restore_record(&self, plugin: &PluginId, record: Publication) -> Result<(), Refused> {
        self.publish(plugin, record)
    }
    fn remove_plugin_records(&self, _plugin: &PluginId) {}
    fn set_plugin_order(&self, _plugins: &[PluginId]) {}
    fn pane_records(&self, _pane: &str, _state: RecordPane) {}
    fn reconcile_records(&self, _world: &World) {}
}

pub trait Clock: Send + Sync {
    /// Wall time, in milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
    /// Time since an arbitrary start that never goes backwards.
    fn monotonic(&self) -> Duration;
    /// How far local time is ahead of UTC at a wall time, in seconds.
    fn utc_offset_s(&self, _at_ms: u64) -> i32 {
        0
    }
}

/// The machine's own clocks.
#[derive(Debug)]
pub struct SystemClock {
    started: std::time::Instant,
}

impl SystemClock {
    pub fn new() -> SystemClock {
        SystemClock { started: std::time::Instant::now() }
    }
}

impl Default for SystemClock {
    fn default() -> SystemClock {
        SystemClock::new()
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        let since_epoch =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        u64::try_from(since_epoch.as_millis()).unwrap_or(u64::MAX)
    }

    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }

    fn utc_offset_s(&self, at_ms: u64) -> i32 {
        // The libc crate deprecates `time_t` on musl ahead of widening it there, and it is still
        // the type `localtime_r` takes on every target.
        #[allow(deprecated)]
        let seconds = libc::time_t::try_from(at_ms / 1000).unwrap_or(0);
        // SAFETY: `tm` is plain data that `localtime_r` fills in, and both pointers are to
        // values that live for the call. A null return leaves `tm` zeroed, which reads as UTC.
        let offset = unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&raw const seconds, &raw mut tm);
            tm.tm_gmtoff
        };
        i32::try_from(offset).unwrap_or(0)
    }
}

/// A clock a test moves by hand. Both readings move together, and nothing else moves them.
#[derive(Debug)]
pub struct FakeClock {
    readings: Mutex<(u64, Duration, i32)>,
}

impl FakeClock {
    /// 2026-01-01T00:00:00Z, so a test's times are the same on every run.
    pub const START_MS: u64 = 1_767_225_600_000;

    pub fn new() -> FakeClock {
        FakeClock::starting_at(FakeClock::START_MS)
    }

    pub fn starting_at(now_ms: u64) -> FakeClock {
        FakeClock { readings: Mutex::new((now_ms, Duration::ZERO, 0)) }
    }

    pub fn advance(&self, by: Duration) {
        let mut readings = self.lock();
        readings.0 += u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        readings.1 += by;
    }

    pub fn set_utc_offset_s(&self, offset_s: i32) {
        self.lock().2 = offset_s;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (u64, Duration, i32)> {
        muster_core::diagnostics::poison::lock(&self.readings, "the fake clock")
    }
}

impl Default for FakeClock {
    fn default() -> FakeClock {
        FakeClock::new()
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.lock().0
    }

    fn monotonic(&self) -> Duration {
        self.lock().1
    }

    fn utc_offset_s(&self, _at_ms: u64) -> i32 {
        self.lock().2
    }
}

/// Where each plugin's durable state is kept.
pub trait PluginStore: Send {
    fn load(&self, plugin: &PluginId) -> Result<Option<Stored>, StoreError>;
    fn save(&self, plugin: &PluginId, stored: &Stored) -> Result<(), StoreError>;
    fn remove(&self, plugin: &PluginId) -> Result<(), StoreError>;
    /// Every plugin's state as the bytes `save` would write, for a handoff.
    fn export(&self) -> Result<Vec<(PluginId, Vec<u8>)>, StoreError>;
    fn import(&self, states: Vec<(PluginId, Vec<u8>)>) -> Result<(), StoreError>;
}

/// The panes, groups and machines as one handler sees them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct World {
    pub panes: Vec<Pane>,
    /// Panes that are closed and can still be reopened, by id.
    pub closed: Vec<String>,
    pub groups: Vec<Group>,
    pub machine: Machine,
    pub person: Person,
}

impl World {
    /// A pane by its id, callsign or a participant name used in a group.
    pub fn pane(&self, reference: &str) -> Option<&Pane> {
        let named =
            |name: &str| self.panes.iter().find(|pane| pane.id == name || pane.callsign == name);
        named(reference).or_else(|| {
            self.groups
                .iter()
                .flat_map(|group| &group.members)
                .filter(|member| member.name == reference)
                .find_map(|member| named(member.pane.as_deref()?))
        })
    }

    pub fn knows_pane(&self, id: &str) -> bool {
        self.panes.iter().any(|pane| pane.id == id) || self.closed.iter().any(|closed| closed == id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Machine {
    pub id: String,
    pub name: String,
    /// The home directory there, which `~/` in a directory filter stands for.
    pub home: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Person {
    pub in_reach: bool,
    pub name: String,
}

/// A pane as a plugin reads it (section 11.2). Every field is the daemon's, copied.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
// Each flag is one the daemon's own pane record holds.
#[allow(clippy::struct_excessive_bools)]
pub struct Pane {
    pub id: String,
    #[serde(with = "optional_word")]
    pub callsign: String,
    #[serde(with = "optional_word")]
    pub name: String,
    pub title: String,
    pub directory: String,
    pub machine: String,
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
    pub rev: u64,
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

impl Default for Pane {
    fn default() -> Pane {
        Pane {
            id: String::new(),
            callsign: String::new(),
            name: String::new(),
            title: String::new(),
            directory: String::new(),
            machine: String::new(),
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
            rev: 0,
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

/// Declares an enum that crosses to Lua as a lowercase word.
macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $word:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $word)] $variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $word),+ }
            }

            pub fn parse(word: &str) -> Option<$name> {
                match word { $($word => Some($name::$variant),)+ _ => None }
            }
        }
    };
}

words!(
    /// The state a pane shows.
    PaneState {
        Working => "working", Blocked => "blocked", Idle => "idle", Waiting => "waiting",
        Stuck => "stuck", Done => "done", Unknown => "unknown", Unreachable => "unreachable",
    }
);

words!(
    /// Where a pane's shown state came from (section 6.1).
    StateSource {
        Hook => "hook", Screen => "screen", Process => "process", Osc7501 => "osc7501",
        Link => "link",
    }
);

words!(
    /// A pane's state without `done`: what the agent is doing, whoever has looked.
    Activity {
        Working => "working", Blocked => "blocked", Idle => "idle", Waiting => "waiting",
        Stuck => "stuck", Unknown => "unknown",
    }
);

words!(
    /// What the typist has queued for a pane.
    Pending { Compaction => "compaction", FollowUp => "follow_up", Line => "line" }
);

words!(
    /// Whether a notice posted now would wait for the participant's turn to end.
    Busy { Busy => "busy", Free => "free", Unknown => "unknown" }
);

words!(
    /// Where a member's wake stands.
    WakeState {
        None => "none", Pending => "pending", Rung => "rung", Unsent => "unsent", Held => "held",
    }
);

words!(
    /// What the daemon could read of a member's prompt.
    PromptRead { Empty => "empty", Covered => "covered", Unreadable => "unreadable" }
);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wait {
    pub number: Option<u64>,
    pub source: Option<String>,
    pub ends_on: Option<String>,
    pub limit_ms: Option<u64>,
    pub reason: String,
    pub since_ms: u64,
    pub ran_out: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Orphan {
    pub number: Option<u64>,
    pub maker_closing: Option<u64>,
    pub maker_label: Option<String>,
    pub kept: bool,
    pub maker: String,
    pub since_ms: u64,
    pub called: Option<String>,
}

/// What the pane's harness manifest allows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one yes-or-no a plugin reads off `pane.can`, which this is the table of"
)]
pub struct Can {
    pub compact: bool,
    /// The compact line takes what to keep, so a compaction may be asked to keep something.
    pub compact_focus: bool,
    pub clear: bool,
    pub read_prompt: bool,
    pub r#type: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Turn {
    pub number: Option<u64>,
    pub since_ms: Option<u64>,
    pub by: Option<String>,
    pub serial: u64,
    pub typed_by: Option<String>,
}

impl Turn {
    fn is_absent(&self) -> bool {
        self.number.is_none() && self.serial == 0 && self.typed_by.is_none()
    }
}

mod optional_turn {
    use super::Turn;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(turn: &Turn, into: S) -> Result<S::Ok, S::Error> {
        (!turn.is_absent()).then_some(turn).serialize(into)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Turn, D::Error> {
        Option::<Turn>::deserialize(from).map(Option::unwrap_or_default)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Episode {
    pub number: u64,
    pub since_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
    pub number: u64,
    pub since_ms: u64,
    pub reported: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadInput {
    pub number: u64,
    pub since_ms: u64,
    pub program: String,
    pub bytes: u32,
    pub pid: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unread {
    pub program: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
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

/// What one member of one group holds unread.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
// Each flag is one the daemon's own answer about a holding carries.
#[allow(clippy::struct_excessive_bools)]
pub struct Holding {
    pub member: String,
    pub pane: Option<String>,
    pub group: String,
    pub member_callsign: Option<String>,
    /// The sequence number of the first message it has not read.
    pub first: u64,
    pub first_at_ms: u64,
    pub authors: Vec<String>,
    pub woken: bool,
    pub wake: WakeState,
    pub held_reason: Option<String>,
    pub can_ring: bool,
    pub prompt: PromptRead,
    pub maker_will_hear: bool,
    pub closed: Option<Closed>,
    pub pane_facts: Option<HoldingPane>,
    /// The machine that knows is not reachable, so this is the last it said.
    pub stale: bool,
}

impl Default for Holding {
    fn default() -> Holding {
        Holding {
            member: String::new(),
            pane: None,
            group: String::new(),
            member_callsign: None,
            first: 0,
            first_at_ms: 0,
            authors: Vec::new(),
            woken: false,
            wake: WakeState::None,
            held_reason: None,
            can_ring: true,
            prompt: PromptRead::Empty,
            maker_will_hear: false,
            closed: None,
            pane_facts: None,
            stale: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Closed {
    pub by: String,
    pub at_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HoldingPane {
    pub activity: Option<Activity>,
    pub state_since_ms: Option<u64>,
    pub agent_starting: bool,
    pub makers: Vec<String>,
    pub unread_input: Option<HeldInput>,
    pub grid: Option<HeldGrid>,
    pub zoomed_on: Option<String>,
    pub prompt_diagnosis: Option<PromptDiagnosis>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drawn_ms_ago: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_kind: Option<String>,
    pub previously_told: bool,
    pub previously_escalated: bool,
    pub epoch: u64,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldInput {
    pub program: String,
    pub bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldGrid {
    pub cols: u32,
    pub rows: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptDiagnosis {
    pub rule: Option<String>,
    pub shape: String,
    pub title_shape: String,
}

/// Declares the observation kinds, each with its name and its bit in [`Wanted`].
macro_rules! kinds {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        /// What an observation is about (section 6.1).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Kind {
            $($variant,)+
            /// `plugin.<id>.<namespace>.<name>`: another plugin called `muster.emit`.
            Plugin,
        }

        impl Kind {
            /// Every kind a daemon sends, without `Plugin`.
            pub const NAMED: &'static [Kind] = &[$(Kind::$variant),+];

            /// The kind's name. `Plugin` has none of its own: its observation carries it.
            pub fn name(self) -> &'static str {
                match self {
                    $(Kind::$variant => $name,)+
                    Kind::Plugin => "plugin",
                }
            }

            pub fn parse(name: &str) -> Option<Kind> {
                match name {
                    $($name => Some(Kind::$variant),)+
                    _ if name.starts_with("plugin.") => Some(Kind::Plugin),
                    _ => None,
                }
            }
        }
    };
}

kinds!(
    PaneOpened => "pane.opened",
    PaneClosed => "pane.closed",
    PaneForgotten => "pane.forgotten",
    PaneState => "pane.state",
    PaneFacts => "pane.facts",
    PaneAgent => "pane.agent",
    PaneSession => "pane.session",
    PaneTurn => "pane.turn",
    PaneUnread => "pane.unread",
    PaneUnreadInput => "pane.unread_input",
    PaneMaker => "pane.maker",
    PaneChanged => "pane.changed",
    PaneHarness => "pane.harness",
    PaneWait => "pane.wait",
    PaneMoved => "pane.moved",
    PaneRest => "pane.rest",
    PaneOrphaned => "pane.orphaned",
    PaneLifecycle => "pane.lifecycle",
    MsgPosted => "msg.posted",
    MsgRead => "msg.read",
    MsgHolding => "msg.holding",
    BusyChanged => "busy.changed",
    PersonReach => "person.reach",
    LinkChanged => "link.changed",
    IntentEnded => "intent.ended",
    Timer => "timer",
    Resync => "resync",
    BannerAnswered => "banner.answered",
    ConfigChanged => "config.changed",
    DaemonStarted => "daemon.started",
);

/// Which observation kinds any loaded listener wants, so that a daemon builds no others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wanted(u64);

impl Wanted {
    pub const NONE: Wanted = Wanted(0);
    pub const ALL: Wanted = Wanted(u64::MAX);

    pub fn bits(self) -> u64 {
        self.0
    }

    pub fn from_bits(bits: u64) -> Wanted {
        Wanted(bits)
    }

    pub fn wants(self, kind: Kind) -> bool {
        self.0 & (1 << kind as u64) != 0
    }

    pub fn add(&mut self, kind: Kind) {
        self.0 |= 1 << kind as u64;
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// What an observation is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    Pane(String),
    Group(String),
    Machine(String),
    None,
}

/// One accepted change, as an owned value.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub kind: Kind,
    /// The full name of a `Kind::Plugin` observation, `plugin.<id>.<namespace>.<name>`. Unused otherwise.
    pub name: Option<String>,
    pub subject: Subject,
    /// False for a pane or group mirrored from a linked daemon.
    pub owned: bool,
    /// The one plugin this is for: an intent's outcome, a durable timer, a banner's answer.
    pub to: Option<PluginId>,
    /// For a pane: its session when the change was accepted.
    pub session: Option<String>,
    /// For a pane: its context generation then.
    pub context_generation: u64,
    /// For a pane: its record's revision then.
    pub rev: u64,
    pub at_ms: u64,
    /// The event's own fields.
    pub body: JsonMap,
}

impl Observation {
    pub fn new(kind: Kind, subject: Subject, at_ms: u64) -> Observation {
        Observation {
            kind,
            name: None,
            subject,
            owned: true,
            to: None,
            session: None,
            context_generation: 0,
            rev: 0,
            at_ms,
            body: JsonMap::new(),
        }
    }

    /// An observation about a pane, carrying the pane's session, context and revision.
    pub fn about(kind: Kind, pane: &Pane, at_ms: u64) -> Observation {
        Observation {
            owned: pane.owned,
            session: pane.session.clone(),
            context_generation: pane.context_generation,
            rev: pane.rev,
            ..Observation::new(kind, Subject::Pane(pane.id.clone()), at_ms)
        }
    }

    #[must_use]
    pub fn with(mut self, field: &str, value: impl Into<Json>) -> Observation {
        self.body.insert(field.to_string(), value.into());
        self
    }

    pub(crate) fn plugin_event(
        mut self,
        plugin: &str,
        namespace: &str,
        name: &str,
        value: Json,
    ) -> Observation {
        self.name = Some(format!("plugin.{plugin}.{namespace}.{name}"));
        self.with("plugin", plugin)
            .with("namespace", namespace)
            .with("name", name)
            .with("value", value)
    }

    #[must_use]
    pub fn only_for(mut self, plugin: &PluginId) -> Observation {
        self.to = Some(plugin.clone());
        self
    }

    /// The name a listener registered for matches against.
    pub fn kind_name(&self) -> &str {
        match (&self.kind, &self.name) {
            (Kind::Plugin, Some(name)) => name,
            (kind, _) => kind.name(),
        }
    }
}

/// When a plugin's post reaches an agent: at once, or once it is idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Delivery {
    Now,
    WhenIdle,
}

/// What every intent takes beside its own fields (`docs/contracts.md`, sections 4.3 and 4.5).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Guards {
    /// What must still be as the caller saw it, checked by the daemon that owns each fact.
    #[serde(skip_serializing_if = "Expect::is_empty")]
    pub expect: Expect,
    /// Conditions that refuse the intent as it is taken up.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unless: Vec<Unless>,
    /// How long a try has before it is given up. Ten minutes when left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub give_up_after_ms: Option<u64>,
}

/// A request to change something (section 6.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "intent", rename_all = "snake_case")]
pub enum Intent {
    Compact {
        pane: String,
        focus: Option<String>,
        #[serde(rename = "then_prompt")]
        then: Option<String>,
        #[serde(flatten)]
        guards: Guards,
    },
    Clear {
        pane: String,
        #[serde(rename = "then_prompt")]
        then: Option<String>,
        #[serde(flatten)]
        guards: Guards,
    },
    TypeWhenReady {
        pane: String,
        text: String,
        #[serde(rename = "as")]
        typed_as: TypedAs,
        #[serde(flatten)]
        guards: Guards,
    },
    Post {
        /// The pane the post is about, which its `expect` and `unless` are checked against.
        pane: Option<String>,
        to: Vec<String>,
        group: Option<String>,
        body: String,
        /// When it reaches its recipients, against the group's own delivery; none for the
        /// group's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery: Option<Delivery>,
        alone: bool,
        options: Vec<String>,
        #[serde(flatten)]
        guards: Guards,
    },
    TellMaker {
        #[serde(rename = "pane")]
        helper: String,
        body: String,
        #[serde(flatten)]
        guards: Guards,
    },
    TellPerson {
        body: String,
        about: Option<String>,
        options: Vec<String>,
        #[serde(flatten)]
        guards: Guards,
    },
    WakeAgain {
        member: String,
        group: String,
        #[serde(flatten)]
        guards: Guards,
    },
    CloseOrphan {
        pane: String,
        #[serde(flatten)]
        guards: Guards,
    },
}

impl Intent {
    pub fn verb(&self) -> Verb {
        match self {
            Intent::Compact { .. } => Verb::Compact,
            Intent::Clear { .. } => Verb::Clear,
            Intent::TypeWhenReady { .. } => Verb::TypeWhenReady,
            Intent::Post { .. } => Verb::Post,
            Intent::TellMaker { .. } => Verb::TellMaker,
            Intent::TellPerson { .. } => Verb::TellPerson,
            Intent::WakeAgain { .. } => Verb::WakeAgain,
            Intent::CloseOrphan { .. } => Verb::CloseOrphan,
        }
    }

    pub fn name(&self) -> &'static str {
        self.verb().as_str()
    }

    /// The pane the intent acts on or is about, when there is one.
    pub fn pane(&self) -> Option<&str> {
        match self {
            Intent::Compact { pane, .. }
            | Intent::Clear { pane, .. }
            | Intent::TypeWhenReady { pane, .. }
            | Intent::CloseOrphan { pane, .. }
            | Intent::TellMaker { helper: pane, .. } => Some(pane),
            Intent::TellPerson { about: pane, .. } | Intent::Post { pane, .. } => pane.as_deref(),
            Intent::WakeAgain { .. } => None,
        }
    }

    pub fn guards(&self) -> &Guards {
        match self {
            Intent::Compact { guards, .. }
            | Intent::Clear { guards, .. }
            | Intent::TypeWhenReady { guards, .. }
            | Intent::Post { guards, .. }
            | Intent::TellMaker { guards, .. }
            | Intent::TellPerson { guards, .. }
            | Intent::WakeAgain { guards, .. }
            | Intent::CloseOrphan { guards, .. } => guards,
        }
    }

    /// Whether its line is followed by a prompt, which is its step `then`.
    pub fn follows(&self) -> bool {
        let then = match self {
            Intent::Compact { then, .. } | Intent::Clear { then, .. } => then.as_deref(),
            _ => None,
        };
        then.is_some_and(|then| !then.trim().is_empty())
    }

    /// What an operation's name is bound to by this intent (`docs/contracts.md`, section 4.4):
    /// its verb, and its pane, or its group and recipients, or its group and member. A call
    /// under the name with any of these different is `operation_reused`, and no other field is
    /// compared.
    pub fn work(&self) -> asked::Work {
        let target = match self {
            Intent::Compact { pane, .. }
            | Intent::Clear { pane, .. }
            | Intent::TypeWhenReady { pane, .. }
            | Intent::CloseOrphan { pane, .. }
            | Intent::TellMaker { helper: pane, .. } => pane.clone(),
            Intent::Post { to, group, .. } => {
                let mut to = to.clone();
                to.sort();
                format!("{}\n{}", group.as_deref().unwrap_or_default(), to.join("\n"))
            }
            Intent::TellPerson { .. } => String::new(),
            Intent::WakeAgain { member, group, .. } => format!("{group}\n{member}"),
        };
        asked::Work { verb: self.verb(), target }
    }

    /// The intent as the flat table a plugin's call was given, with `intent` naming it.
    pub fn described(&self) -> JsonMap {
        match serde_json::to_value(self) {
            Ok(Json::Object(mut fields)) => {
                fields.retain(|_, value| !value.is_null());
                fields
            }
            _ => JsonMap::new(),
        }
    }
}

/// How a call of a verb stands as it returns (`docs/contracts.md`, section 5.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Called {
    /// The number the daemon gave the try this call began or found. None when the call itself
    /// was refused, which begins no try.
    pub submission: Option<u64>,
    /// None while the try is in flight. Otherwise the refusal of the call, or the ending the
    /// operation's binding remembers.
    pub ending: Option<Ending>,
}

impl Called {
    /// A call refused before any try began.
    pub fn refused(reason: Reason) -> Called {
        Called { submission: None, ending: Some(Ending::refused(reason)) }
    }
}

/// A binding as the daemon that was asked keeps it, as far as the runtime reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bound {
    pub work: asked::Work,
    /// The pane the verb acts on, for a verb that acts on one.
    pub pane: Option<String>,
    /// The number of the binding's current try.
    pub submission: u64,
    /// None while that try is in flight.
    pub ending: Option<Ending>,
    pub ended_at_ms: Option<u64>,
}

impl Bound {
    pub fn of(binding: &asked::Binding) -> Bound {
        let on_a_pane = matches!(
            binding.work.verb,
            Verb::Compact | Verb::Clear | Verb::TypeWhenReady | Verb::CloseOrphan | Verb::TellMaker
        );
        Bound {
            work: binding.work.clone(),
            pane: on_a_pane.then(|| binding.work.target.clone()),
            submission: binding.submission,
            ending: binding.ending().cloned(),
            ended_at_ms: binding.ended_at_ms,
        }
    }
}

/// The ending an `intent.ended` carries, read back off its fields.
pub fn ending_of(body: &JsonMap) -> Option<Ending> {
    let word = |name: &str| body.get(name).and_then(Json::as_str);
    Some(Ending {
        outcome: muster_verbs::Outcome::parse(word("outcome")?)?,
        reason: word("reason").and_then(Reason::parse),
        guard: word("guard").and_then(muster_verbs::GuardWord::parse),
        step: word("step").and_then(muster_verbs::Step::parse).unwrap_or(muster_verbs::Step::Line),
        already: body.get("already").and_then(Json::as_bool).unwrap_or(false),
    })
}

/// The `intent.ended` a plugin hears once for each try that ends, built the same way by a
/// daemon and by a test's host. `described` is [`Intent::described`] of the intent that was
/// called, whose `intent` and `pane` the event repeats.
pub fn intent_ended(
    plugin: &PluginId,
    operation: &str,
    submission: u64,
    described: &JsonMap,
    ending: &Ending,
    at_ms: u64,
) -> Observation {
    let word = |name: &str| described.get(name).and_then(Json::as_str).map(str::to_string);
    let subject = word("pane").or_else(|| word("about")).map_or(Subject::None, Subject::Pane);
    let mut ended = Observation::new(Kind::IntentEnded, subject, at_ms)
        .only_for(plugin)
        .with("operation", operation)
        .with("submission", submission)
        .with("intent", word("intent").unwrap_or_default())
        .with("outcome", ending.outcome.as_str())
        .with("step", ending.step.as_str());
    if let Some(reason) = ending.reason {
        ended = ended.with("reason", reason.as_str());
    }
    if let Some(guard) = ending.guard {
        ended = ended.with("guard", guard.as_str());
    }
    if ending.already {
        ended = ended.with("already", true);
    }
    ended
}

/// What `expect` is compared with, read off a pane's record. A daemon checks a guard against
/// this, and `pane:expect(...)` builds a guard from it, so the two cannot name a fact
/// differently.
///
/// An episode is its `number` and the other fields the record has for it, without `since_ms`
/// and an unread input's `bytes` (`docs/contracts.md`, section 4.3): the number alone tells one
/// episode from the next.
pub fn pane_facts(pane: &Pane) -> PaneFacts {
    let text = |value: &str| Scalar::Text(value.to_string());
    let whole = |value: u64| Scalar::Int(i64::try_from(value).unwrap_or(i64::MAX));
    let numbered = |number: u64| EpisodeFacts { number: Some(number), fields: BTreeMap::new() };
    let mut episodes = BTreeMap::new();
    if let Some(work) = pane.work {
        let mut facts = numbered(work.number);
        facts.fields.insert("reported".to_string(), Scalar::Bool(work.reported));
        episodes.insert(muster_verbs::Episode::Work, facts);
    }
    if let Some(rest) = pane.rest {
        episodes.insert(muster_verbs::Episode::Rest, numbered(rest.number));
    }
    if let Some(block) = pane.block {
        episodes.insert(muster_verbs::Episode::Block, numbered(block.number));
    }
    if let Some(wait) = &pane.wait {
        let mut facts = EpisodeFacts { number: wait.number, fields: BTreeMap::new() };
        facts.fields.insert("reason".to_string(), text(&wait.reason));
        facts.fields.insert("ran_out".to_string(), Scalar::Bool(wait.ran_out));
        if let Some(source) = &wait.source {
            facts.fields.insert("source".to_string(), text(source));
        }
        if let Some(ends_on) = &wait.ends_on {
            facts.fields.insert("ends_on".to_string(), text(ends_on));
        }
        if let Some(limit_ms) = wait.limit_ms {
            facts.fields.insert("limit_ms".to_string(), whole(limit_ms));
        }
        episodes.insert(muster_verbs::Episode::Wait, facts);
    }
    if let Some(orphan) = &pane.orphan {
        let mut facts = EpisodeFacts { number: orphan.number, fields: BTreeMap::new() };
        facts.fields.insert("maker".to_string(), text(&orphan.maker));
        facts.fields.insert("kept".to_string(), Scalar::Bool(orphan.kept));
        if let Some(closing) = orphan.maker_closing {
            facts.fields.insert("maker_closing".to_string(), whole(closing));
        }
        if let Some(label) = &orphan.maker_label {
            facts.fields.insert("maker_label".to_string(), text(label));
        }
        episodes.insert(muster_verbs::Episode::Orphan, facts);
    }
    if !pane.turn.is_absent() {
        let mut facts = EpisodeFacts { number: pane.turn.number, fields: BTreeMap::new() };
        if let Some(by) = &pane.turn.by {
            facts.fields.insert("by".to_string(), text(by));
        }
        if pane.turn.serial > 0 {
            facts.fields.insert("serial".to_string(), whole(pane.turn.serial));
        }
        if let Some(typed_by) = &pane.turn.typed_by {
            facts.fields.insert("typed_by".to_string(), text(typed_by));
        }
        episodes.insert(muster_verbs::Episode::Turn, facts);
    }
    if let Some(unread) = &pane.unread_input {
        let mut facts = numbered(unread.number);
        facts.fields.insert("program".to_string(), text(&unread.program));
        facts.fields.insert("pid".to_string(), Scalar::Int(unread.pid.into()));
        episodes.insert(muster_verbs::Episode::UnreadInput, facts);
    }
    PaneFacts {
        session: pane.session.clone(),
        harness: pane.harness.clone(),
        maker: pane.maker.clone(),
        state: Some(pane.state.as_str().to_string()),
        compacting_itself: pane.facts.get("compacting").and_then(Json::as_bool) == Some(true),
        context_generation: Some(pane.context_generation),
        episodes,
    }
}

/// Who a typed turn is attributed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TypedAs {
    Ring,
    Chore,
}

/// Why a request was not taken, as the word a plugin's call returns after `nil`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused {
    pub reason: &'static str,
}

impl Refused {
    pub fn because(reason: &'static str) -> Refused {
        Refused { reason }
    }
}

/// Something a plugin makes visible outside itself that is not a request to act.
#[derive(Clone, Debug, PartialEq)]
pub enum Publication {
    Event {
        namespace: String,
        name: String,
        pane: Option<String>,
        value: Json,
        at_ms: u64,
    },
    /// `set_record` and `delete_record`. No value deletes the record.
    Record {
        namespace: String,
        key: String,
        pane: Option<String>,
        value: Option<Json>,
        durable: bool,
        set_at_ms: u64,
    },
    /// `pane:decorate` and `pane:undecorate`. No decoration removes it.
    Decoration {
        pane: String,
        key: String,
        decoration: Option<Decoration>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordPane {
    Open,
    Closed,
    Forgotten,
}

/// One thing a plugin draws on a pane's row or header (section 12.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Decoration {
    pub kind: DecorationKind,
    pub text: String,
    pub tone: Tone,
    pub progress_percent: Option<u8>,
}

words!(
    DecorationKind { Badge => "badge", Subtitle => "subtitle", Status => "status" }
);

words!(
    /// How a decoration should read. The shell maps it to its own colors.
    Tone { Neutral => "neutral", Info => "info", Ok => "ok", Warn => "warn", Error => "error" }
);

impl DecorationKind {
    /// The longest text the shell draws for this kind, in characters.
    pub fn longest(self) -> usize {
        match self {
            DecorationKind::Badge => 24,
            DecorationKind::Subtitle => 120,
            DecorationKind::Status => 48,
        }
    }
}

/// The limits on what a plugin publishes (sections 12.3 and 14.3). The sizes are checked here,
/// so a test's host and a daemon's refuse the same things. The counts need what the host holds,
/// and each host checks them against these numbers.
pub mod caps {
    use std::time::Duration;

    use super::{Json, Publication, Refused};

    pub const RECORD_VALUE_BYTES: usize = 16 * 1024;
    pub const RECORDS_PER_PLUGIN: usize = 256;
    pub const RECORD_BYTES_PER_PLUGIN: usize = 256 * 1024;
    pub const RECORD_BYTES_PER_DAEMON: usize = 2 * 1024 * 1024;
    pub const EVENT_PAYLOAD_BYTES: usize = 16 * 1024;
    pub const DECORATIONS_PER_PLUGIN_PER_PANE: usize = 4;
    pub const DECORATIONS_PER_PANE: usize = 12;
    pub const INTENTS_WAITING_PER_PLUGIN: usize = 256;

    pub fn check_record_usage(count: usize, size_bytes: usize) -> Result<(), Refused> {
        if count > RECORDS_PER_PLUGIN {
            return Err(Refused::because("too_many_records"));
        }
        if size_bytes > RECORD_BYTES_PER_PLUGIN {
            return Err(Refused::because("records_full"));
        }
        Ok(())
    }

    pub fn record_bytes(
        plugin: &str,
        namespace: &str,
        key: &str,
        pane: Option<&str>,
        json_bytes: usize,
    ) -> usize {
        // Leave room for the source, timestamp and protobuf field headers.
        128 + plugin.len() + namespace.len() + key.len() + pane.map_or(0, str::len) + json_bytes
    }

    #[derive(Debug, Default)]
    pub struct PublicationRate {
        records: Bucket,
        events: Bucket,
    }

    impl PublicationRate {
        pub fn take(&mut self, event: bool, now: Duration) -> Result<(), Refused> {
            let bucket = if event { &mut self.events } else { &mut self.records };
            bucket.take(now)
        }
    }

    #[derive(Debug)]
    struct Bucket {
        credit_ns: u128,
        last: Duration,
    }

    const TOKEN_NS: u128 = 1_000_000_000;
    const BURST_NS: u128 = 40 * TOKEN_NS;

    impl Default for Bucket {
        fn default() -> Self {
            Self { credit_ns: BURST_NS, last: Duration::ZERO }
        }
    }

    impl Bucket {
        fn take(&mut self, now: Duration) -> Result<(), Refused> {
            self.credit_ns =
                (self.credit_ns + 20 * now.saturating_sub(self.last).as_nanos()).min(BURST_NS);
            self.last = now;
            if self.credit_ns < TOKEN_NS {
                return Err(Refused::because("rate_limited"));
            }
            self.credit_ns -= TOKEN_NS;
            Ok(())
        }
    }

    pub fn bytes(value: &Json) -> usize {
        serde_json::to_vec(value).map_or(usize::MAX, |encoded| encoded.len())
    }

    /// Refuses a publication that is too large in itself, whatever else the host holds.
    pub fn check(publication: &Publication) -> Result<(), Refused> {
        match publication {
            Publication::Event { value, .. } if bytes(value) > EVENT_PAYLOAD_BYTES => {
                Err(Refused::because("event_too_large"))
            }
            Publication::Record { value: Some(value), .. } if bytes(value) > RECORD_VALUE_BYTES => {
                Err(Refused::because("record_too_large"))
            }
            Publication::Decoration { decoration: Some(decoration), .. }
                if decoration.text.chars().any(char::is_control) =>
            {
                Err(Refused::because("decoration_contains_control_characters"))
            }
            Publication::Decoration { decoration: Some(decoration), .. }
                if decoration.text.chars().count() > decoration.kind.longest() =>
            {
                Err(Refused::because("decoration_too_long"))
            }
            _ => Ok(()),
        }
    }
}

/// Every plugin's settings, as the host resolved them (section 13).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub plugins: BTreeMap<String, PluginSettings>,
}

/// One plugin's settings: the values at the root, and the values that differ for a pane.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PluginSettings {
    pub root: JsonMap,
    /// By pane id. A pane's table holds only the keys that resolve differently for it.
    pub panes: BTreeMap<String, JsonMap>,
}

#[cfg(test)]
mod tests {
    use muster_verbs::Want;

    use super::*;

    #[test]
    fn a_plugin_name_is_lowercase_and_short() {
        assert!(PluginId::new("compaction").is_ok());
        assert!(PluginId::new("a_2").is_ok());
        for wrong in ["", "Compaction", "2fast", "has-dash", "has.dot", &"a".repeat(33)] {
            assert!(PluginId::new(wrong).is_err(), "{wrong:?} was taken as a name");
        }
    }

    #[test]
    fn a_fake_clock_moves_both_readings_together() {
        let clock = FakeClock::new();
        clock.advance(Duration::from_millis(1500));
        assert_eq!(clock.now_ms(), FakeClock::START_MS + 1500);
        assert_eq!(clock.monotonic(), Duration::from_millis(1500));
    }

    #[test]
    fn an_intent_describes_itself_as_the_call_that_made_it() {
        let intent = Intent::Compact {
            pane: "p1".into(),
            focus: None,
            then: Some("carry on".into()),
            guards: Guards {
                expect: Expect {
                    session: Some(Want::Is("s1".into())),
                    context_generation: Some(Want::Is(4)),
                    ..Expect::default()
                },
                unless: vec![Unless::Pending],
                give_up_after_ms: None,
            },
        };
        let described = Json::Object(intent.described());
        assert_eq!(
            described,
            serde_json::json!({
                "intent": "compact", "pane": "p1", "then_prompt": "carry on",
                "expect": { "session": { "is": "s1" }, "context_generation": { "is": 4 } },
                "unless": ["pending"],
            })
        );
        let unguarded = Intent::Clear { pane: "p1".into(), then: None, guards: Guards::default() };
        assert_eq!(
            Json::Object(unguarded.described()),
            serde_json::json!({ "intent": "clear", "pane": "p1" })
        );
    }

    #[test]
    fn every_kind_parses_back_from_its_name() {
        for kind in Kind::NAMED {
            assert_eq!(Kind::parse(kind.name()), Some(*kind));
        }
        assert_eq!(Kind::parse("plugin.wake.fired"), Some(Kind::Plugin));
        assert_eq!(Kind::parse("pane.exploded"), None);
    }
}
