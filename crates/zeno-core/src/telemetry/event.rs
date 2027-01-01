//! What one telemetry line can say.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::canvas;
use crate::config::OpenUrls;
use crate::input::Action;
use crate::names;

/// The schema version every line carries. A reader skips a line of any other.
pub const VERSION: u8 = 1;

/// The most names one list in an event holds, so that the fullest event still fits on a line.
pub const MOST_NAMES: usize = 32;

/// One line of a telemetry file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub v: u8,
    /// Milliseconds since the Unix epoch, which is also what decides the month's file.
    pub ts_ms: u64,
    pub event: TelemetryEvent,
}

impl Envelope {
    pub fn new(ts_ms: u64, event: TelemetryEvent) -> Envelope {
        Envelope { v: VERSION, ts_ms, event }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TelemetryEvent {
    Action {
        action: ActionRef,
        source: ActionSource,
        /// Absent when the writer did not hear what came of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<Outcome>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane_kind: Option<PaneKind>,
    },
    CliCommand {
        command: CommandRef,
        flag_names: Vec<FlagName>,
        /// The command line did not parse, so `flag_names` is empty.
        usage_error: bool,
        /// The command waits for something to happen, so `duration_ms` is not how long Zeno
        /// took.
        blocking: bool,
        in_pane: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane_id: Option<MintedPaneId>,
        caller: Caller,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<HarnessName>,
        exit_code: i32,
        duration_ms: u64,
    },
    ConfigSnapshot(ConfigSnapshot),
    PaneLifecycle {
        event: PaneEvent,
        pane_id: MintedPaneId,
        pane_kind: PaneKind,
        /// Absent from what a Zeno before 0.41 wrote, and for a pane whose type nobody knows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane_type: Option<PaneTypeName>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<HarnessName>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
    },
    FeatureError {
        subsystem: Subsystem,
        code: ErrorCode,
    },
}

/// How Zeno is set up, as far as the writer knows. A field the writer cannot answer for is
/// absent, which is not the same as a zero or an empty list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    pub trigger: SnapshotTrigger,
    /// Which Zeno wrote this, and so everything the same writer records until its next launch.
    /// Absent from what a Zeno before 0.41 wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zeno_version: Option<ZenoVersion>,
    #[serde(flatten)]
    pub setup: Setup,
}

/// What a [`ConfigSnapshot`] says apart from when, so that two can be compared.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas_policy: Option<CanvasPolicyMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_urls: Option<OpenUrlsPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_custom: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schedule_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_keymap_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_plugins: Option<Vec<PluginName>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_plugins: Option<Vec<PluginName>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_harnesses: Option<Vec<HarnessName>>,
    /// How many names the lists left out: past [`MOST_NAMES`], or not spelled as a name is.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub names_left_out: u32,
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "the signature serde calls")]
fn is_zero(count: &u32) -> bool {
    *count == 0
}

impl Setup {
    /// The names a list holds, with those that do not fit or do not read counted as left out.
    fn listed<'a, T>(
        &mut self,
        names: impl IntoIterator<Item = &'a str>,
        read: impl Fn(&str) -> Option<T>,
    ) -> Vec<T> {
        let mut listed = Vec::new();
        for name in names {
            match read(name) {
                Some(name) if listed.len() < MOST_NAMES => listed.push(name),
                _ => self.names_left_out += 1,
            }
        }
        listed
    }

    #[must_use]
    pub fn with_plugins<'a>(
        mut self,
        enabled: impl IntoIterator<Item = &'a str>,
        disabled: impl IntoIterator<Item = &'a str>,
    ) -> Setup {
        self.enabled_plugins = Some(self.listed(enabled, PluginName::new));
        self.disabled_plugins = Some(self.listed(disabled, PluginName::new));
        self
    }

    #[must_use]
    pub fn with_harnesses<'a>(mut self, names: impl IntoIterator<Item = &'a str>) -> Setup {
        self.configured_harnesses = Some(self.listed(names, HarnessName::new));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionRef {
    Core(CoreAction),
    Plugin { plugin: PluginName, name: PluginItemName },
}

/// One of Zeno's own actions, spelled as `[keymap]` spells it after `core.`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreAction(pub Action);

impl ActionRef {
    /// A plugin's action by its registered id, `<plugin>.<name>`. **Take the id from the
    /// registration, never from a request**, which can hold anything.
    pub fn of_plugin(id: &str) -> Option<ActionRef> {
        let (plugin, name) = id.split_once('.')?;
        Some(ActionRef::Plugin {
            plugin: PluginName::new(plugin)?,
            name: PluginItemName::new(name)?,
        })
    }
}

impl Serialize for CoreAction {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0.as_str())
    }
}

impl<'de> Deserialize<'de> for CoreAction {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<CoreAction, D::Error> {
        let name = String::deserialize(deserializer)?;
        Action::parse(&name)
            .map(CoreAction)
            .ok_or_else(|| de::Error::custom("not an action this build has"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandRef {
    Core { path: Vec<CommandWord> },
    Plugin { plugin: PluginName, command: PluginItemName },
    Unknown,
}

/// Declares enums of fixed answers, each written in snake case.
macro_rules! answers {
    ($($(#[$doc:meta])* $name:ident { $($answer:ident),+ $(,)? })+) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($answer),+ }
    )+};
}

answers! {
    ActionSource { Chord, Menu, OmniBar, Plugin, Api, CanvasBridge, Link }
    Outcome { Ok, Refused }
    PaneKind { Terminal, Canvas, Conversation, Rows }
    /// Who ran a command, as far as its own environment says.
    Caller { Agent, Human, Unknown }
    SnapshotTrigger { Launch, Reload }
    /// What an HTML canvas may do (`canvas_policy`).
    CanvasPolicyMode { Unrestricted, Offline, NoScripts }
    OpenUrlsPolicy { Allow, Deny }
    PaneEvent {
        Created, Closed, Reopened, Hidden, Shown, Zoomed, Crashed, Stuck, Compacted, Restarted,
        Unreachable, HarnessDetected,
    }
    Subsystem { SshTunnel, ConfigReload, PluginLoad, WakeHold, ScheduleRun, Canvas, DaemonHandoff }
    /// What went wrong, without the message that said so, which can hold a path.
    ErrorCode { Refused, TimedOut, Unreachable, Invalid, Unreadable, Unwritable, Failed }
}

impl From<canvas::CanvasPolicyMode> for CanvasPolicyMode {
    fn from(mode: canvas::CanvasPolicyMode) -> CanvasPolicyMode {
        match mode {
            canvas::CanvasPolicyMode::Unrestricted => CanvasPolicyMode::Unrestricted,
            canvas::CanvasPolicyMode::Offline => CanvasPolicyMode::Offline,
            canvas::CanvasPolicyMode::NoScripts => CanvasPolicyMode::NoScripts,
        }
    }
}

impl From<OpenUrls> for OpenUrlsPolicy {
    fn from(policy: OpenUrls) -> OpenUrlsPolicy {
        match policy {
            OpenUrls::Allow => OpenUrlsPolicy::Allow,
            OpenUrls::Deny => OpenUrlsPolicy::Deny,
        }
    }
}

/// Declares name types that hold only text `$accepts` takes, whether built here or read back.
macro_rules! names {
    ($($(#[$doc:meta])* $name:ident: $accepts:path;)+) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
        pub struct $name(String);

        impl $name {
            pub fn new(name: &str) -> Option<$name> {
                $accepts(name).then(|| $name(name.to_string()))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<$name, D::Error> {
                let name = String::deserialize(deserializer)?;
                $name::new(&name).ok_or_else(|| {
                    de::Error::custom(concat!("not spelled as a ", stringify!($name), " is"))
                })
            }
        }
    )+};
}

names! {
    /// A plugin's registered name.
    PluginName: is_word;
    /// The registered name of an action or a command a plugin declares.
    PluginItemName: is_word;
    /// The id in a harness's manifest.
    HarnessName: is_word;
    /// One word of a command Zeno's own grammar declares, such as `pane` or `new`.
    CommandWord: is_word;
    /// A flag's declared name. **Take it from the grammar's declaration, never from the command
    /// line**: a flag's value can be one plain word too, and nothing here could tell.
    FlagName: is_word;
    /// The id Zeno drew for a pane. **Take it from the pane, never from an argument**: some
    /// names a person could give one, such as `pagebreaks`, are spelled as an id is.
    MintedPaneId: is_minted_pane;
    /// A pane type that Zeno ships, such as `canvas` or `files.browser`, or
    /// [`PaneTypeName::other`] for every other one.
    PaneTypeName: is_type;
    /// A release's number, or a development build's such as `0.40.1-dev`.
    ZenoVersion: is_version;
}

impl PaneTypeName {
    /// A type Zeno does not ship, whose name a person gave.
    pub fn other() -> PaneTypeName {
        PaneTypeName("other".to_string())
    }
}

impl ZenoVersion {
    pub fn running() -> Option<ZenoVersion> {
        ZenoVersion::new(env!("CARGO_PKG_VERSION"))
    }
}

fn is_word(text: &str) -> bool {
    text.len() <= 32
        && text.starts_with(|first: char| first.is_ascii_lowercase())
        && text.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn is_type(text: &str) -> bool {
    text.split_once('.')
        .map_or_else(|| is_word(text), |(plugin, name)| is_word(plugin) && is_word(name))
}

fn is_minted_pane(text: &str) -> bool {
    names::is_spelled_as_minted(text, 'p')
}

fn is_version(text: &str) -> bool {
    let parts: Vec<&str> = text.strip_suffix("-dev").unwrap_or(text).split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| (1..=4).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::MAXIMUM_LINE_BYTES;

    fn pane() -> MintedPaneId {
        MintedPaneId::new("p1w3r07bsd").unwrap()
    }

    fn word<T>(read: impl Fn(&str) -> Option<T>, text: &str) -> T {
        read(text).unwrap()
    }

    /// One of each event, and the line it is.
    fn pane_lines() -> Vec<(TelemetryEvent, &'static str)> {
        vec![
            (
                TelemetryEvent::PaneLifecycle {
                    event: PaneEvent::Crashed,
                    pane_id: pane(),
                    pane_kind: PaneKind::Terminal,
                    pane_type: None,
                    harness: None,
                    duration_ms: Some(5),
                    exit_code: None,
                    signal: Some(11),
                },
                r#"{"kind":"pane_lifecycle","event":"crashed","pane_id":"p1w3r07bsd","pane_kind":"terminal","duration_ms":5,"signal":11}"#,
            ),
            (
                TelemetryEvent::PaneLifecycle {
                    event: PaneEvent::Created,
                    pane_id: pane(),
                    pane_kind: PaneKind::Rows,
                    pane_type: Some(word(PaneTypeName::new, "files.browser")),
                    harness: None,
                    duration_ms: None,
                    exit_code: None,
                    signal: None,
                },
                r#"{"kind":"pane_lifecycle","event":"created","pane_id":"p1w3r07bsd","pane_kind":"rows","pane_type":"files.browser"}"#,
            ),
        ]
    }

    fn lines() -> Vec<(TelemetryEvent, &'static str)> {
        vec![
            (
                TelemetryEvent::Action {
                    action: ActionRef::Core(CoreAction(Action::SplitRight)),
                    source: ActionSource::OmniBar,
                    outcome: Some(Outcome::Ok),
                    pane_kind: Some(PaneKind::Terminal),
                },
                r#"{"kind":"action","action":{"core":"split_right"},"source":"omni_bar","outcome":"ok","pane_kind":"terminal"}"#,
            ),
            (
                TelemetryEvent::Action {
                    action: ActionRef::Plugin {
                        plugin: word(PluginName::new, "scratchpad"),
                        name: word(PluginItemName::new, "toggle"),
                    },
                    source: ActionSource::CanvasBridge,
                    outcome: None,
                    pane_kind: None,
                },
                r#"{"kind":"action","action":{"plugin":{"plugin":"scratchpad","name":"toggle"}},"source":"canvas_bridge"}"#,
            ),
            (
                TelemetryEvent::CliCommand {
                    command: CommandRef::Core {
                        path: vec![word(CommandWord::new, "pane"), word(CommandWord::new, "new")],
                    },
                    flag_names: vec![word(FlagName::new, "run")],
                    usage_error: false,
                    blocking: false,
                    in_pane: true,
                    pane_id: Some(pane()),
                    caller: Caller::Agent,
                    harness: Some(word(HarnessName::new, "claude")),
                    exit_code: 0,
                    duration_ms: 12,
                },
                r#"{"kind":"cli_command","command":{"core":{"path":["pane","new"]}},"flag_names":["run"],"usage_error":false,"blocking":false,"in_pane":true,"pane_id":"p1w3r07bsd","caller":"agent","harness":"claude","exit_code":0,"duration_ms":12}"#,
            ),
            (
                TelemetryEvent::CliCommand {
                    command: CommandRef::Unknown,
                    flag_names: Vec::new(),
                    usage_error: true,
                    blocking: false,
                    in_pane: false,
                    pane_id: None,
                    caller: Caller::Unknown,
                    harness: None,
                    exit_code: 2,
                    duration_ms: 1,
                },
                r#"{"kind":"cli_command","command":"unknown","flag_names":[],"usage_error":true,"blocking":false,"in_pane":false,"caller":"unknown","exit_code":2,"duration_ms":1}"#,
            ),
            (
                TelemetryEvent::ConfigSnapshot(ConfigSnapshot {
                    trigger: SnapshotTrigger::Launch,
                    zeno_version: Some(word(ZenoVersion::new, "0.40.1-dev")),
                    setup: Setup {
                        canvas_policy: Some(CanvasPolicyMode::NoScripts),
                        open_urls: Some(OpenUrlsPolicy::Allow),
                        include_count: Some(0),
                        ..Setup::default()
                    },
                }),
                r#"{"kind":"config_snapshot","trigger":"launch","zeno_version":"0.40.1-dev","canvas_policy":"no_scripts","open_urls":"allow","include_count":0}"#,
            ),
            (
                TelemetryEvent::FeatureError {
                    subsystem: Subsystem::SshTunnel,
                    code: ErrorCode::TimedOut,
                },
                r#"{"kind":"feature_error","subsystem":"ssh_tunnel","code":"timed_out"}"#,
            ),
        ]
    }

    #[test]
    fn every_event_is_written_as_its_line_and_read_back() {
        for (event, line) in lines().into_iter().chain(pane_lines()) {
            let envelope = Envelope::new(7, event);
            let written = serde_json::to_string(&envelope).unwrap();
            assert_eq!(written, format!(r#"{{"v":1,"ts_ms":7,"event":{line}}}"#));
            assert_eq!(serde_json::from_str::<Envelope>(&written).unwrap(), envelope);
        }
    }

    #[test]
    fn a_name_cannot_hold_what_a_person_wrote() {
        let private = [
            "/Users/someone/src",
            "~/notes",
            "https://example.com",
            "fix the login bug",
            "--token=abc",
            "token=abc",
            "Someone",
            "a@b.c",
            "",
            "-x",
            "naïve",
            "a-name-longer-than-thirty-two-bytes",
            "line\nbreak",
        ];
        for text in private {
            assert_eq!(PluginName::new(text), None, "{text:?}");
            assert_eq!(FlagName::new(text), None, "{text:?}");
            assert_eq!(MintedPaneId::new(text), None, "{text:?}");
            assert_eq!(PaneTypeName::new(text), None, "{text:?}");
            let read = serde_json::from_value::<HarnessName>(text.into());
            assert!(read.is_err(), "{text:?} was read back as a name");
        }
        assert_eq!(PaneTypeName::new("files.browser.extra"), None);
        assert_eq!(MintedPaneId::new("my_pane"), None);
        assert_eq!(MintedPaneId::new("t1w3r07bsd"), None, "a tab's name");
    }

    #[test]
    fn the_fullest_snapshot_fits_on_a_line() {
        let names: Vec<String> = (0..40).map(|n| format!("{}{n:02}", "a".repeat(30))).collect();
        let names = || names.iter().map(String::as_str);
        let setup = Setup {
            canvas_policy: Some(CanvasPolicyMode::NoScripts),
            open_urls: Some(OpenUrlsPolicy::Allow),
            theme_custom: Some(false),
            include_count: Some(u32::MAX),
            config_schedule_count: Some(u32::MAX),
            custom_keymap_count: Some(u32::MAX),
            daemon_count: Some(u32::MAX),
            ..Setup::default()
        }
        .with_plugins(names(), names())
        .with_harnesses(names());
        assert_eq!(setup.names_left_out, 24);
        let snapshot = ConfigSnapshot {
            trigger: SnapshotTrigger::Reload,
            zeno_version: ZenoVersion::new("9999.9999.9999-dev"),
            setup,
        };
        let envelope = Envelope::new(u64::MAX, TelemetryEvent::ConfigSnapshot(snapshot));
        assert!(serde_json::to_vec(&envelope).unwrap().len() < MAXIMUM_LINE_BYTES);
    }

    #[test]
    fn a_name_that_does_not_read_is_counted_rather_than_recorded() {
        let setup = Setup::default().with_harnesses(["claude", "My Agent"]);
        assert_eq!(setup.configured_harnesses, Some(vec![HarnessName::new("claude").unwrap()]));
        assert_eq!(setup.names_left_out, 1);
    }

    #[test]
    fn a_version_is_three_numbers_and_the_one_running_reads() {
        assert!(ZenoVersion::running().is_some());
        for text in ["0.40", "0.40.0.1", "0.40.x", "0..1", "0.40.0-my-branch", "v0.40.0", ""] {
            assert_eq!(ZenoVersion::new(text), None, "{text}");
        }
    }

    #[test]
    fn a_snapshot_from_before_versions_were_recorded_still_reads() {
        let line = r#"{"kind":"config_snapshot","trigger":"launch","include_count":0}"#;
        let TelemetryEvent::ConfigSnapshot(snapshot) = serde_json::from_str(line).unwrap() else {
            panic!("a snapshot reads as one");
        };
        assert_eq!(snapshot.zeno_version, None);
    }
}
