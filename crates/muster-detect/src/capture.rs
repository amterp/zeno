//! A pane's screen as detection reads it, saved to a file a person asked for, so that a
//! manifest can be judged against it later with no pane and no daemon.
//!
//! A capture holds everything detection reads: the screen as drawn, the same screen as typed
//! (faint cells blanked, which is what the prompt is read from), the title, the last OSC 9
//! payload, and the processes in the pane's foreground. Its keys for the first four, and for the
//! agent, are the conformance corpus's (`corpus/conformance/agent-detection*.json`), so a
//! capture can become a case, and a hand-written screen needs nothing but `screen`.
//!
//! A screen can hold anything that was printed or typed in the pane, and a command line can hold
//! a secret, so a capture is only ever taken on a request that names it.

use serde::{Deserialize, Serialize};

use crate::identify::{Probe, probe};
use crate::manifest::{Explanation, Input, Manifest};
use crate::process::{Job, Process, Processes};
use crate::{Agent, Manifests};

/// The format a capture is written in. A reader refuses a later one, since it cannot know what
/// that format added.
pub const CAPTURE_FORMAT: u32 = 1;

/// One screen, saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Capture {
    /// The format, [`CAPTURE_FORMAT`] when Muster wrote it. Absent in a hand-written screen.
    #[serde(default = "first_format")]
    pub capture: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u16>,
    /// The agent the daemon had found in the pane, by its manifest's id: which agent's rules to
    /// read the screen with when no foreground was recorded to identify one from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The detection text: each row without trailing whitespace, trailing blank rows dropped,
    /// joined and ended by a newline (`crate::screen_text`).
    pub screen: String,
    /// The screen as typed: a line for each of `screen`'s and a character for each character,
    /// every faint cell blank. The same as `screen` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed: Option<String>,
    /// The terminal's title as the program set it.
    #[serde(default)]
    pub title: String,
    /// The last OSC 9 payload, raw.
    #[serde(default)]
    pub progress: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<Foreground>,
}

fn first_format() -> u32 {
    CAPTURE_FORMAT
}

/// The pane's foreground when the screen was captured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Foreground {
    /// The pane's own process, its shell.
    pub shell: u32,
    /// The terminal's foreground process group.
    pub group: u32,
    /// Every process in that group.
    pub processes: Vec<RecordedProcess>,
}

/// A process in the foreground, as the kernel described it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordedProcess {
    pub pid: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv0: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    /// The `MUSTER_AGENT` it was started with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Which agent a capture's foreground holds, and how it was told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identified {
    pub agent: Agent,
    /// The process the agent was found as, and the name it was recognized by; none when the
    /// capture recorded no foreground and its `agent` was taken as it stands.
    pub process: Option<(u32, String)>,
    /// Found by the process's `MUSTER_AGENT` rather than its name.
    pub by_hint: bool,
}

impl Capture {
    /// Reads a capture, refusing a format later than this build's.
    pub fn parse(json: &str) -> Result<Capture, String> {
        let capture: Capture = serde_json::from_str(json).map_err(|error| error.to_string())?;
        if capture.capture > CAPTURE_FORMAT {
            return Err(format!(
                "it is capture format {}, and this Muster reads format {CAPTURE_FORMAT} and \
                 earlier; read it with the Muster that wrote it, or a newer one",
                capture.capture
            ));
        }
        Ok(capture)
    }

    /// The screen, ended with a newline as detection's always is. A hand-written screen that
    /// leaves it off is read as if it had it, since a rule anchored with `$` depends on it.
    pub fn screen(&self) -> String {
        if self.screen.is_empty() || self.screen.ends_with('\n') {
            self.screen.clone()
        } else {
            format!("{}\n", self.screen)
        }
    }

    /// The title as a manifest's `osc_title` region sees it.
    pub fn title(&self) -> String {
        crate::title(&self.title)
    }

    /// What `manifest` makes of this screen, rule by rule.
    pub fn explain(&self, manifest: &Manifest) -> Explanation {
        let screen = self.screen();
        let title = self.title();
        let input = Input { screen: &screen, title: &title, progress: &self.progress };
        manifest.explain(input, self.typed.as_deref().unwrap_or(&screen))
    }

    /// The agent a daemon would judge this screen as: the one the capture names, as a pane's
    /// record names the agent it published, when `manifests` know it, or else the one they find
    /// in the recorded foreground, probed as a pane's detection probes it. The process is the
    /// one the probe found the agent as, and is absent when the probe found another or none.
    pub fn identify(&self, manifests: &Manifests) -> Option<Identified> {
        let named = self.agent.as_deref().and_then(|agent| manifests.agent_named(agent));
        let probed = self.identify_in_foreground(manifests);
        let agent = named.or_else(|| probed.as_ref().map(|found| found.agent.clone()))?;
        match probed {
            Some(found) if found.agent == agent => Some(found),
            _ => Some(Identified { agent, process: None, by_hint: false }),
        }
    }

    /// The agent `manifests` find in the recorded foreground alone, as a pane's detection probes
    /// it, whatever agent the capture names: whether a manifest's names pick out this program,
    /// which is what somebody writing one asks.
    pub fn identify_in_foreground(&self, manifests: &Manifests) -> Option<Identified> {
        let foreground = self.foreground.as_ref()?;
        let Probe { agent, pid, process_name, .. } =
            probe(foreground.shell, Some(foreground.group), foreground, manifests);
        let agent = agent?;
        let by_hint = pid.is_some_and(|pid| {
            foreground.agent_hint(pid).and_then(|hint| manifests.agent_named(&hint)).as_ref()
                == Some(&agent)
        });
        Some(Identified { agent, process: pid.zip(process_name), by_hint })
    }
}

impl Foreground {
    fn job(&self) -> Job {
        let processes = self
            .processes
            .iter()
            .map(|recorded| Process {
                pid: recorded.pid,
                parent: None,
                name: recorded.name.clone(),
                argv0: recorded.argv0.clone(),
                argv: recorded.argv.clone(),
            })
            .collect();
        Job { group: self.group, processes }
    }
}

impl Processes for Foreground {
    fn leader(&self, group: u32) -> Option<Job> {
        let job = self.job();
        let leader = job.leader()?.clone();
        (group == self.group).then(|| Job { group, processes: vec![leader] })
    }

    fn job(&self, _shell: u32, group: u32) -> Option<Job> {
        (group == self.group).then(|| Foreground::job(self))
    }

    fn agent_hint(&self, pid: u32) -> Option<String> {
        self.processes.iter().find(|process| process.pid == pid)?.hint.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Draft;
    use std::path::Path;

    const MANIFEST: &str = r#"
id = "tally"
min_engine_version = 5
aliases = ["tally-tui"]

[[rules]]
id = "counting"
state = "working"
region = "bottom_lines(2)"
contains = ["counting"]

[[rules]]
id = "ready"
state = "idle"
priority = 1
region = "bottom_lines(2)"
line_regex = ['^> ']
prompt = '^> '
"#;

    fn manifests() -> Manifests {
        let draft = Draft {
            manifest: crate::Written::parse(MANIFEST).unwrap(),
            text: MANIFEST,
            path: Path::new("tally.toml"),
        };
        Manifests::load_with_draft(&crate::Sources::default(), draft).0
    }

    fn foreground(processes: Vec<RecordedProcess>) -> Foreground {
        Foreground { shell: 10, group: 20, processes }
    }

    fn process(pid: u32, name: &str, hint: Option<&str>) -> RecordedProcess {
        RecordedProcess {
            pid,
            name: name.to_string(),
            argv0: None,
            argv: Some(vec![name.to_string()]),
            hint: hint.map(str::to_string),
        }
    }

    #[test]
    fn a_hand_written_screen_needs_only_its_text() {
        let capture = Capture::parse(r#"{"screen": "tally\n> half typed"}"#).unwrap();
        assert_eq!(capture.capture, CAPTURE_FORMAT);
        assert_eq!(capture.screen(), "tally\n> half typed\n", "ended as detection's screen is");
        let manifest = Manifest::parse(MANIFEST).unwrap();
        let explained = capture.explain(&manifest);
        assert_eq!(explained.detection.rule.as_deref(), Some("ready"));
        assert_eq!(explained.prompt, Some(crate::Prompt::Holds("half typed".to_string())));
    }

    #[test]
    fn the_prompt_is_read_from_the_typed_screen() {
        let capture = Capture {
            typed: Some("> \n".to_string()),
            ..Capture::parse(r#"{"screen": "> a faint suggestion\n"}"#).unwrap()
        };
        let explained = capture.explain(&Manifest::parse(MANIFEST).unwrap());
        assert_eq!(explained.prompt, Some(crate::Prompt::Empty));
    }

    #[test]
    fn a_later_format_and_an_unknown_key_are_refused() {
        let later = Capture::parse(r#"{"capture": 2, "screen": ""}"#).unwrap_err();
        assert!(later.contains("format 2"), "{later}");
        assert!(Capture::parse(r#"{"screen": "", "scren": ""}"#).is_err());
    }

    #[test]
    fn a_capture_round_trips_through_its_json() {
        let capture = Capture {
            capture: CAPTURE_FORMAT,
            columns: Some(80),
            rows: Some(24),
            agent: Some("tally".to_string()),
            screen: "> \n".to_string(),
            typed: Some("> \n".to_string()),
            title: "tally".to_string(),
            progress: "4;1;40".to_string(),
            foreground: Some(foreground(vec![process(20, "tally", None)])),
        };
        let json = serde_json::to_string(&capture).unwrap();
        assert_eq!(Capture::parse(&json).unwrap(), capture);
    }

    #[test]
    fn the_foreground_is_identified_by_name_or_by_hint() {
        let manifests = manifests();
        let by_name = Capture {
            foreground: Some(foreground(vec![process(20, "tally-tui", None)])),
            ..Capture::parse(r#"{"screen": ""}"#).unwrap()
        };
        let found = by_name.identify(&manifests).unwrap();
        assert_eq!(found.agent, Agent::new("tally"));
        assert_eq!(found.process, Some((20, "tally-tui".to_string())), "the name it went by");
        assert!(!found.by_hint);

        let by_hint = Capture {
            foreground: Some(foreground(vec![process(20, "node", Some("tally"))])),
            ..by_name.clone()
        };
        let found = by_hint.identify(&manifests).unwrap();
        assert_eq!(found.agent, Agent::new("tally"));
        assert!(found.by_hint);

        let nothing = Capture {
            foreground: Some(foreground(vec![process(20, "vim", None)])),
            ..by_name.clone()
        };
        assert_eq!(nothing.identify(&manifests), None);
    }

    #[test]
    fn the_named_agent_is_judged_by_even_where_the_foreground_says_otherwise() {
        let manifests = manifests();
        let unprobed = Capture {
            agent: Some("tally".to_string()),
            foreground: Some(foreground(vec![process(20, "vim", None)])),
            ..Capture::parse(r#"{"screen": ""}"#).unwrap()
        };
        let found = unprobed.identify(&manifests).unwrap();
        assert_eq!(found, Identified { agent: Agent::new("tally"), process: None, by_hint: false });

        let probed = Capture {
            foreground: Some(foreground(vec![process(20, "tally-tui", None)])),
            ..unprobed.clone()
        };
        let found = probed.identify(&manifests).unwrap();
        assert_eq!(found.process, Some((20, "tally-tui".to_string())), "the probe agrees");

        let unknown = Capture { agent: Some("nope".to_string()), ..probed };
        assert_eq!(unknown.identify(&manifests).unwrap().agent, Agent::new("tally"));
    }

    /// A manifest being written asks whether its names pick out the program running, so the
    /// agent the pane published does not answer for the foreground.
    #[test]
    fn the_foreground_alone_answers_whatever_agent_is_named() {
        let manifests = manifests();
        let named_otherwise = Capture {
            agent: Some("nope".to_string()),
            foreground: Some(foreground(vec![process(20, "tally-tui", None)])),
            ..Capture::parse(r#"{"screen": ""}"#).unwrap()
        };
        let found = named_otherwise.identify_in_foreground(&manifests).unwrap();
        assert_eq!(found.agent, Agent::new("tally"));
        assert_eq!(found.process, Some((20, "tally-tui".to_string())));

        let named_but_absent = Capture {
            agent: Some("tally".to_string()),
            foreground: Some(foreground(vec![process(20, "vim", None)])),
            ..named_otherwise.clone()
        };
        assert_eq!(named_but_absent.identify_in_foreground(&manifests), None);
        let screen_only = Capture { foreground: None, ..named_but_absent };
        assert_eq!(screen_only.identify_in_foreground(&manifests), None);
    }

    #[test]
    fn with_no_foreground_the_named_agent_is_taken() {
        let capture = Capture::parse(r#"{"agent": "tally-tui", "screen": ""}"#).unwrap();
        let found = capture.identify(&manifests()).unwrap();
        assert_eq!(found, Identified { agent: Agent::new("tally"), process: None, by_hint: false });
        let unknown = Capture::parse(r#"{"agent": "nope", "screen": ""}"#).unwrap();
        assert_eq!(unknown.identify(&manifests()), None);
    }
}
