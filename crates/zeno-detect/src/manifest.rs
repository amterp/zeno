//! One agent's detection manifest: what it is called, and the rules that read its screen.
//!
//! Ported from herdr v0.8.0 `src/detect/manifest.rs` and the version type in
//! `src/detect/manifest_update.rs` (Apache-2.0), and changed: the loader, remote catalog and
//! `agent.explain` are gone, a rule's region is parsed once when the manifest is compiled
//! rather than on every evaluation, and a manifest may name `script_paths`.
//!
//! What a manifest means is this file. herdr's manifests are data written against herdr's
//! engine, so each thing here - how a region is sliced, that `contains` is case-folded and
//! `line_regex` per line, that the first of two equal-priority rules wins, that a known agent
//! with nothing matching is idle - is reproduced exactly rather than improved.

mod explain;
mod region;

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use regex::Regex;
use serde::Deserialize;

use crate::{State, resume};
pub use explain::{Explanation, RegionText, RuleReading};
use region::{Definitions, RawRegion, RawRow, Region, Screen};

/// The manifest engine this crate implements. 1 to 3 are herdr's, so herdr's manifests keep
/// the gates they were written with; 4 is herdr's engine 3 plus `script_paths`, 5 adds a
/// rule's `prompt`, 6 lets a working rule carry one, read where its `prompt_region` says, and
/// 7 adds the `current_prompt` region, Codex's composer alone, 8 a `[session]` table saying
/// how to rename the harness's session, 9 the `bar_prompt` region, a prompt box drawn with a
/// bar down its left side, with a rule's `prompt_margin` and `prompt_placeholder`, 11 a
/// `[session]` `compact`, the line that compacts the session's context, 12 a `[session]`
/// `resume`, the command that starts a session again after a daemon restart, 13 `own_processes`, the
/// names the harness runs its own binary under for work that is not a session, and 14 a
/// `[server]` table, the subcommand under which that binary serves sessions other than its own,
/// 15 a `[session]` `resume_keeps`, the flags a resume carries when it cannot carry the rest,
/// and a rule's `shows`, what a screen hiding the prompt shows, 16 an idle rule's `waiting`,
/// the work of its own an agent at its prompt is waiting on, and 17 a `[session]`
/// `wakes_when_jobs_end`, saying that a job the agent started starts its next turn when it ends,
/// and 18 `[session] image_paste`, allowing image paths in a readable composer. Engine 19 adds
/// `defer_idle_while_working`, holding idle reports behind a positive working signal. Engine 20
/// adds `[session]` `clear`, the line that empties the session's context, and `resume_files`, the
/// flags whose value may name a file a resume drops once it has gone. Engine 21 lets manifests
/// define their own screen regions. Engine 22 adds `trust_osc_7501`. Engine 23 adds `extends`, a
/// manifest made of another harness's with some of it replaced, which only the loader can read.
/// Engine 24 adds `compaction_queue`. Engine 25 can paste only a compaction's focus. Engine 26 adds
/// `own_arguments`, the first arguments the harness starts its own binary with for work that is not
/// a session.
pub const ENGINE_VERSION: u32 = 26;
const OWN_ARGUMENTS_ENGINE_VERSION: u32 = 26;
const PASTED_FOCUS_ENGINE_VERSION: u32 = 25;
const COMPACTION_QUEUE_ENGINE_VERSION: u32 = 24;

/// The engine version that introduced `extends`.
pub(crate) const EXTENDS_ENGINE_VERSION: u32 = 23;

const TRUST_OSC_7501_ENGINE_VERSION: u32 = 22;
const DEFINED_REGIONS_ENGINE_VERSION: u32 = 21;
const DEFER_IDLE_ENGINE_VERSION: u32 = 19;

/// The engine version that introduced a rule's `prompt`.
const PROMPT_ENGINE_VERSION: u32 = 5;

/// The engine version that introduced a working rule's `prompt`, and `prompt_region`.
const PROMPT_AT_WORK_ENGINE_VERSION: u32 = 6;

/// The engine version that introduced the `current_prompt` region.
const CURRENT_PROMPT_ENGINE_VERSION: u32 = 7;

/// The engine version that introduced the `[session]` table.
const SESSION_ENGINE_VERSION: u32 = 8;

/// The engine version that introduced the `bar_prompt` region, `prompt_margin` and
/// `prompt_placeholder`.
const BAR_PROMPT_ENGINE_VERSION: u32 = 9;

/// The engine version that introduced `[session]` `compact`.
const COMPACT_ENGINE_VERSION: u32 = 11;

/// The engine version that introduced `[session]` `clear`.
const CLEAR_ENGINE_VERSION: u32 = 20;

/// The engine version that introduced `[session]` `resume_files`.
const RESUME_FILES_ENGINE_VERSION: u32 = 20;

/// The engine version that introduced `[session]` `resume`, `resume_drops` and `resume_values`.
const RESUME_ENGINE_VERSION: u32 = 12;

/// The engine version that introduced `own_processes`.
const OWN_PROCESSES_ENGINE_VERSION: u32 = 13;

/// The engine version that introduced the `[server]` table.
const SERVER_ENGINE_VERSION: u32 = 14;

/// The engine version that introduced `[session]` `resume_keeps`, and a `resume` without
/// `{args}`, for a harness whose flags have not been recorded going along.
const KEEPS_ENGINE_VERSION: u32 = 15;

/// The engine version that introduced a rule's `shows`.
const SHOWS_ENGINE_VERSION: u32 = 15;

/// The engine version that introduced a rule's `waiting`.
const WAITING_ENGINE_VERSION: u32 = 16;

/// The engine version that introduced `[session]` `wakes_when_jobs_end`.
const JOBS_WAKE_ENGINE_VERSION: u32 = 17;

/// Where a `[session]` compact's template takes what to keep, when its harness takes one.
const FOCUS_PLACEHOLDER: &str = "{focus}";
const PASTED_FOCUS_PLACEHOLDER: &str = "{pasted_focus}";

/// What a `[session]` rename's template is filled in with.
const NAME_PLACEHOLDER: &str = "{name}";

/// The engine version that introduced the `top_non_empty_lines` region, in herdr.
const TOP_NON_EMPTY_LINES_ENGINE_VERSION: u32 = 3;

const MAX_RULES_PER_MANIFEST: usize = 128;
const MAX_GATE_DEPTH: usize = 8;
const MAX_TOTAL_GATES: usize = 512;
const MAX_MATCHERS_PER_GATE: usize = 32;
const MAX_TOTAL_MATCHERS: usize = 1024;
const MAX_MATCHER_CHARS: usize = 512;

/// What a manifest is evaluated against. Each part is empty when there is nothing to say,
/// which matches exactly as herdr's engine did before it read OSC at all.
#[derive(Debug, Clone, Copy, Default)]
pub struct Input<'a> {
    /// The detection text (`crate::screen_text`).
    pub screen: &'a str,
    /// The terminal's title, normalized (`crate::title`).
    pub title: &'a str,
    /// The last OSC 9 payload, raw (`crate::Progress`).
    pub progress: &'a str,
}

impl<'a> Input<'a> {
    /// This input's screen, with no title or progress.
    #[must_use]
    pub fn screen_alone(self) -> Input<'a> {
        Input { screen: self.screen, ..Input::default() }
    }
}

/// What of an input a verdict was reached on ([`Manifest::read`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    /// The screen without its title or progress.
    ScreenAlone,
    /// The screen with its title and progress.
    WithOsc,
}

/// A manifest's verdict on one input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub state: State,
    /// The state was read off chrome the agent draws for exactly that state - a prompt box, a
    /// permission menu, a spinner - so it needs no confirming. herdr kept a flag per state
    /// (`visible_idle`, `visible_blocker`, `visible_working`), each true only alongside its own
    /// state, which is this one flag.
    pub visible: bool,
    /// A rule matched that says the screen is something to wait out - a transcript viewer,
    /// a picker - rather than evidence of any state.
    pub skip_state_update: bool,
    /// The id of the rule that decided, or none for the idle fallback and unknown agents.
    pub rule: Option<String>,
    /// What an agent read as idle is waiting on, in words, when a rule with `waiting` matches:
    /// work of its own that wakes it when it ends.
    pub waiting: Option<String>,
}

/// What an agent's prompt holds, read off its screen ([`Manifest::prompt`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompt {
    Empty,
    /// Text someone or something typed, its runs of whitespace one space each, a prompt
    /// wrapped over several lines read as one.
    Holds(String),
}

impl Detection {
    /// What a pane with no identified agent is.
    pub fn unknown() -> Self {
        Detection::fallback(State::Unknown)
    }

    pub(crate) fn fallback(state: State) -> Self {
        Detection { state, visible: false, skip_state_update: false, rule: None, waiting: None }
    }
}

/// A manifest that parsed, validated and compiled.
#[derive(Debug, Clone)]
#[expect(clippy::struct_excessive_bools, reason = "independent manifest capabilities")]
pub struct Manifest {
    id: String,
    version: Option<Version>,
    aliases: Vec<String>,
    script_paths: Vec<String>,
    /// The argv[0] names the harness runs its own binary under for work that is not a session,
    /// such as Codex's sandbox process: the agent's process, but not the agent.
    own_processes: Vec<String>,
    /// The first arguments the harness starts its own binary with for work that is not a session,
    /// where the process keeps the agent's name.
    own_arguments: Vec<String>,
    defer_idle_while_working: bool,
    trust_osc_7501: bool,
    server: Option<Server>,
    regions: Definitions,
    rules: Vec<Rule>,
    /// What typed at the agent's empty prompt renames its session, with `{name}` for the name.
    rename: Option<String>,
    /// What typed at the agent's empty prompt compacts its context, with `{focus}` where the
    /// harness takes what to keep, if it takes it.
    compact: Option<String>,
    /// What typed at the agent's empty prompt empties its context and begins a new session.
    clear: Option<String>,
    /// The command that starts the session again after a daemon restart.
    resume: Option<resume::Spelling>,
    /// Whether a job the agent started in the background starts its next turn when it ends.
    wakes_when_jobs_end: bool,
    image_paste: bool,
}

/// The harness's binary serving sessions other than its own, as Codex's shared app-server does:
/// what it runs carries the environment of whichever session started it, so nothing below it
/// can say which pane it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// The subcommand the harness's binary was run with: the word after the one naming it.
    pub subcommand: String,
    /// What a person does so that the harness runs each session's work in that session.
    pub remedy: String,
}

#[derive(Debug, Clone)]
struct Rule {
    id: String,
    state: State,
    priority: i32,
    region: Region,
    /// The region as the manifest spells it, for an explanation to name.
    region_name: String,
    visible: bool,
    skip_state_update: bool,
    gate: Gate,
    /// Where the prompt's text starts on its line, for a rule that decides the screen is the
    /// agent at its prompt, or at work with its prompt showing.
    prompt: Option<Regex>,
    compaction_queue: bool,
    /// Where on the screen the prompt is read, when not the rule's own region.
    prompt_region: Option<Region>,
    prompt_region_name: Option<String>,
    /// What the harness draws at the start of each of the prompt's lines after the first, which
    /// is not typed text.
    prompt_margin: Option<Regex>,
    /// What an empty prompt holds when the harness draws a suggestion in it without making it
    /// faint, so it reads as typed.
    prompt_placeholder: Option<Regex>,
    /// What a screen this rule decides shows over the agent's prompt, in words.
    shows: Option<String>,
    /// What the agent this rule reads as idle is waiting on, in words.
    waiting: Option<String>,
}

#[derive(Debug, Clone)]
struct Gate {
    all: Vec<Gate>,
    any: Vec<Gate>,
    not: Vec<Gate>,
    /// Lowercased, since the text they are looked for in is.
    contains: Vec<String>,
    regex: Vec<Regex>,
    line_regex: Vec<Regex>,
}

impl Manifest {
    /// Parses, validates and compiles a manifest. The error is a sentence about the manifest,
    /// for a log line that also names where it came from.
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let mut raw = toml::from_str::<RawManifest>(text).map_err(|error| error.to_string())?;
        if let Some(base) = &raw.extends {
            return Err(format!(
                "it extends {base}, and a manifest that extends another is read only by the \
                 manifest loader, which finds its base among the manifests it has loaded"
            ));
        }
        if (raw.rows.is_some() || raw.regions.is_some())
            && raw.min_engine_version.unwrap_or(0) < DEFINED_REGIONS_ENGINE_VERSION
        {
            return Err(format!(
                "manifest-defined rows and regions need min_engine_version {DEFINED_REGIONS_ENGINE_VERSION} or newer"
            ));
        }
        let regions = Definitions::new(
            raw.rows.take().unwrap_or_default(),
            raw.regions.take().unwrap_or_default(),
        )?;
        validate(&raw, &regions)?;
        compile(raw, regions)
    }

    /// The engine a manifest says it needs, read without holding it to this engine's schema -
    /// so that a manifest written for a newer engine is refused for that, rather than for
    /// whichever of its new keys the strict parse trips on first.
    pub fn required_engine(text: &str) -> Option<u32> {
        let table = toml::from_str::<toml::Table>(text).ok()?;
        u32::try_from(table.get("min_engine_version")?.as_integer()?).ok()
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn version(&self) -> Option<&Version> {
        self.version.as_ref()
    }

    /// The names the agent answers to besides its id.
    pub fn aliases(&self) -> &[String] {
        &self.aliases
    }

    /// Package paths that identify the agent when a runtime runs a script inside one.
    pub fn script_paths(&self) -> &[String] {
        &self.script_paths
    }

    /// The argv[0] names the harness runs its own binary under for work that is not a session.
    pub fn own_processes(&self) -> &[String] {
        &self.own_processes
    }

    /// The first arguments the harness starts its own binary with for work that is not a session.
    pub fn own_arguments(&self) -> &[String] {
        &self.own_arguments
    }

    /// `command`, a resume recorded from a process that was one of the harness's helpers, less the
    /// argument that made it one, and that argument; None when it holds none.
    pub(crate) fn resume_without_own_argument(
        &self,
        command: &[String],
    ) -> Option<(Vec<String>, String)> {
        let values = self.resume.as_ref().map_or(&[][..], |resume| &resume.values);
        let mut words = command.iter().enumerate().skip(1);
        while let Some((at, word)) = words.next() {
            if self.own_arguments.contains(word) {
                let mut command = command.to_vec();
                let removed = command.remove(at);
                return Some((command, removed));
            }
            if values.contains(word) {
                words.next();
            }
        }
        None
    }

    pub(crate) fn defers_idle_while_working(&self) -> bool {
        self.defer_idle_while_working
    }

    pub(crate) fn trusts_osc_7501(&self) -> bool {
        self.trust_osc_7501
    }

    /// How the harness's binary looks when it serves sessions other than its own, if it does.
    pub fn server(&self) -> Option<&Server> {
        self.server.as_ref()
    }

    /// Every rule is evaluated; the highest priority that matches wins, the earlier of two
    /// equal ones; and a known agent that matches nothing is idle.
    pub fn evaluate(&self, input: Input<'_>) -> Detection {
        let mut screen = Screen::new(input, &self.regions);
        let mut detection = match self.decide(&mut screen, true) {
            Some(rule) => Detection {
                state: rule.state,
                visible: rule.visible,
                skip_state_update: rule.skip_state_update,
                rule: Some(rule.id.clone()),
                waiting: None,
            },
            None => Detection::fallback(State::Idle),
        };
        if detection.state == State::Idle {
            detection.waiting = self.waits_on(&mut screen).map(str::to_string);
        }
        detection
    }

    /// What detection publishes for `input`, and what of it was read. The screen is read alone
    /// first, as herdr did, and a screen to wait out (`skip_state_update`) found there is the
    /// verdict; any other screen is read again with its title and progress.
    pub fn read(&self, input: Input<'_>) -> (Detection, Pass) {
        match self.screen_alone_verdict(input.screen) {
            Some(alone) => (alone, Pass::ScreenAlone),
            None => (self.evaluate(input), Pass::WithOsc),
        }
    }

    /// The verdict on `screen` read alone, when it is a screen to wait out and so decides
    /// without the title or progress ([`Manifest::read`]'s first pass).
    pub fn screen_alone_verdict(&self, screen: &str) -> Option<Detection> {
        let alone = self.evaluate(Input { screen, ..Input::default() });
        alone.skip_state_update.then_some(alone)
    }

    /// What the screen the rule `rule` decides shows over the agent's prompt, in words, when the
    /// rule says.
    pub fn shows(&self, rule: &str) -> Option<&str> {
        self.rules.iter().find(|each| each.id == rule)?.shows.as_deref()
    }

    /// Whether any rule can say the screen is the agent at its prompt: an agent whose manifest
    /// has none is never read as at an empty prompt.
    pub fn reads_prompt(&self) -> bool {
        self.rules.iter().any(|rule| rule.prompt.is_some())
    }

    pub(crate) fn has_idle_rule(&self) -> bool {
        self.rules.iter().any(|rule| rule.state == State::Idle && rule.waiting.is_none())
    }

    /// Whether a rule can read the prompt of the agent at work, which takes what is typed there
    /// into its running turn: what an urgent ring needs.
    pub fn reads_prompt_at_work(&self) -> bool {
        self.rules.iter().any(|rule| {
            rule.prompt.is_some() && rule.state == State::Working && !rule.compaction_queue
        })
    }

    pub fn queues_while_compacting(&self) -> bool {
        self.rules.iter().any(|rule| rule.compaction_queue)
    }

    /// The line that, typed at the agent's empty prompt with a Return, renames its session to
    /// `name`; none when the manifest does not say how.
    pub fn session_rename(&self, name: &str) -> Option<String> {
        self.rename.as_ref().map(|template| template.replace(NAME_PLACEHOLDER, name))
    }

    /// The line that, typed at the agent's empty prompt with a Return, compacts its session's
    /// context, keeping `focus` where the harness takes one. None when the manifest does not say
    /// how; an error when a focus was given and the harness takes none, since dropping it would
    /// compact away what the caller asked to keep.
    pub fn session_compact(&self, focus: Option<&str>) -> Option<Result<String, String>> {
        let template = self.compact.as_ref()?;
        let placeholder = if self.compact_paste_prefix().is_some() {
            PASTED_FOCUS_PLACEHOLDER
        } else {
            FOCUS_PLACEHOLDER
        };
        let focus = focus.map(str::trim).filter(|focus| !focus.is_empty());
        if focus.is_some() && !template.contains(placeholder) {
            return Some(Err(format!(
                "{}'s compaction, `{template}`, takes nothing to keep, so it cannot be given a \
                 focus. Compact it without one.",
                self.id
            )));
        }
        Some(Ok(template.replace(placeholder, focus.unwrap_or_default()).trim().to_string()))
    }

    /// The command prefix typed outside the paste when the template ends in a pasted focus.
    pub(crate) fn compact_paste_prefix(&self) -> Option<&str> {
        self.compact.as_deref()?.trim().strip_suffix(PASTED_FOCUS_PLACEHOLDER)
    }

    /// The line that, typed at the agent's empty prompt with a Return, empties its context and
    /// begins a new session. None when the manifest does not say how.
    pub fn session_clear(&self) -> Option<&str> {
        self.clear.as_deref()
    }

    /// Whether a job the agent started in the background starts its next turn when it ends, so
    /// that a wait it declared on one ends with that turn. Unsaid, it does not.
    pub fn wakes_when_jobs_end(&self) -> bool {
        self.wakes_when_jobs_end
    }

    pub fn image_paste(&self) -> bool {
        self.image_paste
    }

    /// The command, as arguments, that starts the session with id `session` again after the
    /// pane it ran in was lost to a daemon restart, carrying what of `arguments` - the ones the
    /// agent was running with - can be carried. `named` is the agent's `ZENO_RESUME`, which is
    /// the command when it is one, and the manifest's is when it is not. None when the manifest
    /// does not say how: only its flags tell which arguments a named command could carry.
    pub(crate) fn has_session_resume(&self) -> bool {
        self.resume.is_some()
    }

    pub fn session_resume(
        &self,
        session: &str,
        arguments: &[String],
        named: Option<&str>,
    ) -> Option<resume::Resume> {
        let manifest = self.resume.as_ref()?;
        Some(match named.map(|named| resume::Spelling::named(named, manifest)) {
            Some(Ok(spelling)) => spelling.resume(session, arguments),
            Some(Err(why)) => {
                resume::Resume { ignored: Some(why), ..manifest.resume(session, arguments) }
            }
            None => manifest.resume(session, arguments),
        })
    }

    /// What the agent's prompt holds, when the rule that decides the screen is one that says
    /// it is idle at its prompt; none when it is anything else - a dialog, a menu, at work, or
    /// nothing a rule recognizes.
    ///
    /// `typed` is the same screen with every cell nobody typed blanked - a suggestion drawn
    /// faint, say - and has a line for each of `input.screen`'s, with as many characters. The
    /// rule is decided and its region found on the screen as drawn, since what frames a prompt
    /// may be drawn faint too; only the prompt's own text is read from `typed`.
    pub fn prompt(&self, input: Input<'_>, typed: &str) -> Option<Prompt> {
        self.idle_prompt(input, typed, None)
    }

    fn idle_prompt(
        &self,
        input: Input<'_>,
        typed: &str,
        draft_rows: Option<&mut Vec<usize>>,
    ) -> Option<Prompt> {
        let mut screen = Screen::new(input, &self.regions);
        let rule = self.decide(&mut screen, true).filter(|rule| rule.state == State::Idle)?;
        read_prompt(rule, &mut screen, typed, draft_rows)
    }

    /// The rows above the prompt of an agent idle at it, which hold its last turn: the prompt and
    /// the status lines below it are left out. None when the screen is anything else, or when a
    /// pane is too short to show more than the row touching the prompt, which can be its frame.
    pub(crate) fn above_prompt<'a>(&self, input: Input<'a>) -> Option<&'a str> {
        let mut screen = Screen::new(input, &self.regions);
        let rule = self.decide(&mut screen, true).filter(|rule| rule.state == State::Idle)?;
        let marker = rule.prompt.as_ref()?;
        let (start, region) = prompt_region(rule, &mut screen)?;
        let above = &input.screen[..start];
        let found = region.lines().any(|line| marker.is_match(line));
        let (turn, _) = above.strip_suffix('\n')?.rsplit_once('\n')?;
        (found && !turn.trim().is_empty()).then_some(above)
    }

    /// What the prompt holds of an agent at work, for an agent that takes what is typed while
    /// it works into the turn it is running; none when the screen is anything else.
    ///
    /// Two rules have to agree. The one deciding the screen with its title says the agent is
    /// working, and the one deciding the screen alone, title and progress left out, is a
    /// working rule that says where the prompt is. The second is what keeps a dialog, a menu
    /// or a viewer from being read as the prompt: a title says what the agent is doing, never
    /// what a keystroke would land in, so a title rule outranking them must not decide here.
    pub fn prompt_at_work(&self, input: Input<'_>, typed: &str) -> Option<Prompt> {
        self.working_prompt(input, typed, false, None)
    }

    pub fn prompt_while_compacting(&self, input: Input<'_>, typed: &str) -> Option<Prompt> {
        self.working_prompt(input, typed, true, None)
    }

    fn working_prompt(
        &self,
        input: Input<'_>,
        typed: &str,
        compaction_queue: bool,
        draft_rows: Option<&mut Vec<usize>>,
    ) -> Option<Prompt> {
        let mut screen = Screen::new(input, &self.regions);
        self.decide(&mut screen, true).filter(|rule| rule.state == State::Working)?;
        let rule = self.decide(&mut screen, false).filter(|rule| {
            rule.state == State::Working && rule.compaction_queue == compaction_queue
        })?;
        let rule = if compaction_queue {
            Self::first(
                self.rules.iter().filter(|rule| rule.state == State::Idle && rule.prompt.is_some()),
                &mut screen,
                false,
            )?
        } else {
            rule
        };
        read_prompt(rule, &mut screen, typed, draft_rows)
    }

    /// The rule that decides: every rule is evaluated, and the highest priority that matches
    /// wins, the earlier of two equal ones.
    fn decide(&self, screen: &mut Screen<'_, '_>, with_osc: bool) -> Option<&Rule> {
        Self::first(self.rules.iter().filter(|rule| rule.waiting.is_none()), screen, with_osc)
    }

    /// What the highest of the rules with `waiting` that match says an agent read as idle is
    /// waiting on. They never decide the state, so a screen another rule reads otherwise - a
    /// menu opened over the prompt - is never made idle by what still runs behind it.
    fn waits_on(&self, screen: &mut Screen<'_, '_>) -> Option<&str> {
        Self::first(self.rules.iter().filter(|rule| rule.waiting.is_some()), screen, true)?
            .waiting
            .as_deref()
    }

    /// The highest priority of `rules` that matches, the earlier of two equal ones.
    fn first<'a>(
        rules: impl Iterator<Item = &'a Rule>,
        screen: &mut Screen<'_, '_>,
        with_osc: bool,
    ) -> Option<&'a Rule> {
        let mut matched: Option<&Rule> = None;
        for rule in rules {
            if !rule.gate.matches_text(screen.slice(rule.region, with_osc)) {
                continue;
            }
            match matched {
                Some(previous) if previous.priority >= rule.priority => {}
                _ => matched = Some(rule),
            }
        }
        matched
    }
}

/// Where on the screen the region holding `rule`'s prompt starts, and the region.
fn prompt_region<'a>(rule: &Rule, screen: &mut Screen<'a, '_>) -> Option<(usize, &'a str)> {
    let region = screen.slice(rule.prompt_region.unwrap_or(rule.region), false);
    let screen = screen.text();
    let start = (region.as_ptr() as usize).checked_sub(screen.as_ptr() as usize)?;
    (start + region.len() <= screen.len()).then_some((start, region))
}

/// What the prompt holds, on a screen `rule` decides: read from the line its marker is found
/// on, in its prompt region, to the region's end.
fn read_prompt(
    rule: &Rule,
    screen: &mut Screen<'_, '_>,
    typed: &str,
    draft_rows: Option<&mut Vec<usize>>,
) -> Option<Prompt> {
    let marker = rule.prompt.as_ref()?;
    let (start, region) = prompt_region(rule, screen)?;
    let screen = screen.text();
    let first = screen[..start].matches('\n').count();
    let count = region.lines().count();
    let drawn: Vec<&str> = screen.lines().skip(first).take(count).collect();
    let typed: Vec<&str> = typed.lines().skip(first).take(count).collect();
    let (at, found) = drawn.iter().enumerate().find_map(|(at, line)| {
        marker.find(line).map(|found| (at, line[..found.end()].chars().count()))
    })?;
    let after = |line: Option<&&str>, skip: usize| -> String {
        line.map_or(String::new(), |line| line.chars().skip(skip).collect())
    };
    let margin = |line: &str| {
        rule.prompt_margin
            .as_ref()
            .and_then(|margin| margin.find(line))
            .map_or(0, |found| line[..found.end()].chars().count())
    };
    let held: Vec<String> = std::iter::once(after(typed.get(at), found))
        .chain((at + 1..drawn.len()).map(|index| after(typed.get(index), margin(drawn[index]))))
        .collect();
    let joined = held.iter().flat_map(|line| line.split_whitespace()).collect::<Vec<_>>().join(" ");
    let placeholder =
        rule.prompt_placeholder.as_ref().is_some_and(|placeholder| placeholder.is_match(&joined));
    if joined.is_empty() || placeholder {
        return Some(Prompt::Empty);
    }
    if let Some(rows) = draft_rows {
        rows.extend(held.iter().enumerate().filter_map(|(offset, line)| {
            (!line.trim().is_empty()).then_some(first + at + offset + 1)
        }));
    }
    Some(Prompt::Holds(joined))
}

impl Gate {
    fn matches_text(&self, text: &str) -> bool {
        self.matches(text, &text.to_lowercase())
    }

    fn matches(&self, text: &str, lower: &str) -> bool {
        self.contains.iter().all(|needle| lower.contains(needle.as_str()))
            && self.regex.iter().all(|regex| regex.is_match(text))
            && self.line_regex.iter().all(|regex| text.lines().any(|line| regex.is_match(line)))
            && self.all.iter().all(|nested| nested.matches(text, lower))
            && (self.any.is_empty() || self.any.iter().any(|nested| nested.matches(text, lower)))
            && !self.not.iter().any(|nested| nested.matches(text, lower))
    }
}

/// A manifest's version: dotted numbers, compared numerically, with trailing zero segments
/// insignificant - so `2026.06.10.1` is older than `2026.07.1` and `1.2.0` equals `1.2`.
#[derive(Debug, Clone)]
pub struct Version(String);

impl Version {
    pub fn parse(value: &str) -> Result<Version, String> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err("version must not be empty".to_string());
        }
        for segment in trimmed.split('.') {
            if segment.is_empty() {
                return Err(format!("version {trimmed:?} contains an empty segment"));
            }
            if !segment.chars().all(|ch| ch.is_ascii_digit()) {
                return Err(format!("version {trimmed:?} must be dotted numeric"));
            }
            segment
                .parse::<u64>()
                .map_err(|_| format!("version {trimmed:?} contains an oversized segment"))?;
        }
        Ok(Version(trimmed.to_string()))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Version::parse(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        // Every segment was checked to parse when the version was.
        let number = |segment: &str| segment.parse::<u64>().unwrap_or(0);
        let mut left = self.0.split('.');
        let mut right = other.0.split('.');
        loop {
            match (left.next(), right.next()) {
                (Some(l), Some(r)) => match number(l).cmp(&number(r)) {
                    Ordering::Equal => {}
                    ordering => return ordering,
                },
                (Some(l), None) if number(l) != 0 => return Ordering::Greater,
                (None, Some(r)) if number(r) != 0 => return Ordering::Less,
                (Some(_), None) | (None, Some(_)) => {}
                (None, None) => return Ordering::Equal,
            }
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    id: String,
    version: Option<Version>,
    min_engine_version: Option<u32>,
    #[serde(rename = "updated_at")]
    _updated_at: Option<String>,
    /// Read only to refuse it with a sentence of its own: the loader resolves it before parsing.
    extends: Option<String>,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    script_paths: Vec<String>,
    #[serde(default)]
    own_processes: Vec<String>,
    #[serde(default)]
    own_arguments: Vec<String>,
    /// Read only to refuse the old key name and point to `own_processes`.
    helpers: Option<toml::Value>,
    #[serde(default)]
    defer_idle_while_working: bool,
    #[serde(default)]
    trust_osc_7501: bool,
    server: Option<RawServer>,
    rows: Option<Vec<RawRow>>,
    regions: Option<BTreeMap<String, RawRegion>>,
    #[serde(default)]
    rules: Vec<RawRule>,
    session: Option<RawSession>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServer {
    subcommand: String,
    remedy: String,
}

/// How the harness's session is named, as a person at its prompt would name it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSession {
    rename: Option<String>,
    /// Read only to refuse the removed key and point to `[wake_socket]` in `adapter.toml`.
    wake: Option<toml::Value>,
    compact: Option<String>,
    clear: Option<String>,
    resume: Option<Vec<String>>,
    #[serde(default)]
    resume_drops: Vec<String>,
    #[serde(default)]
    resume_values: Vec<String>,
    #[serde(default)]
    resume_keeps: Vec<String>,
    #[serde(default)]
    resume_files: Vec<String>,
    #[serde(default)]
    wakes_when_jobs_end: bool,
    #[serde(default)]
    image_paste: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(clippy::struct_excessive_bools, reason = "these are the manifest's own keys")]
struct RawRule {
    id: String,
    state: Option<RawState>,
    #[serde(default)]
    priority: i32,
    #[serde(default = "default_region")]
    region: String,
    #[serde(default)]
    visible_idle: bool,
    #[serde(default)]
    visible_blocker: bool,
    #[serde(default)]
    visible_working: bool,
    #[serde(default)]
    skip_state_update: bool,
    // The gate's fields, spelled out rather than flattened: serde cannot deny unknown fields
    // through a flatten, and a misspelt matcher has to be refused rather than never match.
    #[serde(default)]
    all: Vec<RawGate>,
    #[serde(default)]
    any: Vec<RawGate>,
    #[serde(default, rename = "not")]
    not_gate: Vec<RawGate>,
    #[serde(default)]
    contains: Vec<String>,
    #[serde(default)]
    regex: Vec<String>,
    #[serde(default)]
    line_regex: Vec<String>,
    prompt: Option<String>,
    #[serde(default)]
    compaction_queue: bool,
    prompt_region: Option<String>,
    prompt_margin: Option<String>,
    prompt_placeholder: Option<String>,
    shows: Option<String>,
    waiting: Option<String>,
}

impl RawRule {
    fn gate(&self) -> RawGate {
        RawGate {
            all: self.all.clone(),
            any: self.any.clone(),
            not_gate: self.not_gate.clone(),
            contains: self.contains.clone(),
            regex: self.regex.clone(),
            line_regex: self.line_regex.clone(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGate {
    #[serde(default)]
    all: Vec<RawGate>,
    #[serde(default)]
    any: Vec<RawGate>,
    #[serde(default, rename = "not")]
    not_gate: Vec<RawGate>,
    #[serde(default)]
    contains: Vec<String>,
    #[serde(default)]
    regex: Vec<String>,
    #[serde(default)]
    line_regex: Vec<String>,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RawState {
    Idle,
    Working,
    Blocked,
    Unknown,
}

impl From<RawState> for State {
    fn from(value: RawState) -> Self {
        match value {
            RawState::Idle => State::Idle,
            RawState::Working => State::Working,
            RawState::Blocked => State::Blocked,
            RawState::Unknown => State::Unknown,
        }
    }
}

fn default_region() -> String {
    "whole_recent".to_string()
}

fn validate(manifest: &RawManifest, regions: &Definitions) -> Result<(), String> {
    if manifest.trust_osc_7501
        && manifest.min_engine_version.unwrap_or(0) < TRUST_OSC_7501_ENGINE_VERSION
    {
        return Err(format!(
            "trust_osc_7501 needs min_engine_version {TRUST_OSC_7501_ENGINE_VERSION} or newer"
        ));
    }
    if manifest.defer_idle_while_working
        && manifest.min_engine_version.unwrap_or(0) < DEFER_IDLE_ENGINE_VERSION
    {
        return Err(format!(
            "defer_idle_while_working needs min_engine_version {DEFER_IDLE_ENGINE_VERSION} or newer"
        ));
    }
    if manifest.rules.is_empty() {
        return Err("manifest must contain at least one rule".to_string());
    }
    if manifest.rules.len() > MAX_RULES_PER_MANIFEST {
        return Err(format!(
            "manifest contains {} rules, max is {MAX_RULES_PER_MANIFEST}",
            manifest.rules.len()
        ));
    }

    let mut complexity = Complexity::default();
    for rule in &manifest.rules {
        if rule.id.trim().is_empty() {
            return Err("manifest rule id must not be empty".to_string());
        }
        if rule.compaction_queue
            && (rule.state != Some(RawState::Working)
                || rule.prompt.is_some()
                || manifest.min_engine_version.unwrap_or(0) < COMPACTION_QUEUE_ENGINE_VERSION)
        {
            return Err(format!(
                "rule {} uses compaction_queue, which needs state = \"working\", the harness's \
                 idle composer, and min_engine_version {COMPACTION_QUEUE_ENGINE_VERSION} or later",
                rule.id
            ));
        }
        if rule.skip_state_update {
            if rule.state != Some(RawState::Unknown) {
                return Err(format!(
                    "rule {} uses skip_state_update without state = \"unknown\"",
                    rule.id
                ));
            }
            if rule.visible_idle || rule.visible_blocker || rule.visible_working {
                return Err(format!(
                    "rule {} uses skip_state_update with visible state evidence",
                    rule.id
                ));
            }
        }
        let region = Region::parse(&rule.region, regions).ok_or_else(|| {
            format!("rule {} uses invalid region: {}", rule.id, rule.region.trim())
        })?;
        if matches!(region, Region::TopNonEmptyLines(_))
            && manifest
                .min_engine_version
                .is_some_and(|version| version < TOP_NON_EMPTY_LINES_ENGINE_VERSION)
        {
            return Err(format!(
                "rule {} uses top_non_empty_lines but min_engine_version is below \
                 {TOP_NON_EMPTY_LINES_ENGINE_VERSION}",
                rule.id
            ));
        }
        validate_legacy_prompt_region(manifest, rule, &rule.region)?;
        if rule.prompt.is_some()
            || rule.prompt_region.is_some()
            || rule.prompt_margin.is_some()
            || rule.prompt_placeholder.is_some()
        {
            validate_prompt(manifest, rule, region, regions)?;
        }
        validate_gate(&rule.gate(), "rule", 0, &mut complexity)
            .map_err(|error| format!("rule {} has invalid matcher gates: {error}", rule.id))?;
        if rule.shows.is_some() {
            validate_shows(manifest, rule)?;
        }
        if rule.waiting.is_some() {
            validate_waiting(manifest, rule)?;
        }
    }
    if let Some(session) = &manifest.session {
        validate_session(manifest, session)?;
    }
    validate_own_processes(manifest)?;
    validate_own_arguments(manifest)?;
    validate_server(manifest)
}

/// `shows` names what hides the prompt, so it belongs on a rule whose screen does: one to wait
/// out, or one the agent is blocked at.
fn validate_shows(manifest: &RawManifest, rule: &RawRule) -> Result<(), String> {
    if !rule.skip_state_update && rule.state != Some(RawState::Blocked) {
        return Err(format!(
            "rule {} uses shows without skip_state_update or state = \"blocked\"",
            rule.id
        ));
    }
    if rule.shows.as_deref().is_some_and(|shows| shows.trim().is_empty()) {
        return Err(format!("rule {} has an empty shows", rule.id));
    }
    if manifest.min_engine_version.unwrap_or(0) < SHOWS_ENGINE_VERSION {
        return Err(format!(
            "rule {} uses shows but min_engine_version is below {SHOWS_ENGINE_VERSION}",
            rule.id
        ));
    }
    Ok(())
}

/// `waiting` says what an agent at its prompt waits on, so it belongs on a rule about idle; and
/// such a rule only says so of a screen another rule reads idle, so it decides nothing - no
/// visible evidence, and no prompt.
fn validate_waiting(manifest: &RawManifest, rule: &RawRule) -> Result<(), String> {
    if rule.state != Some(RawState::Idle) {
        return Err(format!("rule {} uses waiting without state = \"idle\"", rule.id));
    }
    if rule.visible_idle || rule.prompt.is_some() {
        return Err(format!(
            "rule {} uses waiting with visible_idle or prompt, but decides no state",
            rule.id
        ));
    }
    if rule.waiting.as_deref().is_some_and(|waiting| waiting.trim().is_empty()) {
        return Err(format!("rule {} has an empty waiting", rule.id));
    }
    if manifest.min_engine_version.unwrap_or(0) < WAITING_ENGINE_VERSION {
        return Err(format!(
            "rule {} uses waiting but min_engine_version is below {WAITING_ENGINE_VERSION}",
            rule.id
        ));
    }
    Ok(())
}

/// A server is matched by the word after the one naming its agent, so the subcommand is one whole
/// word; the remedy is said to a person, so it says something.
fn validate_server(manifest: &RawManifest) -> Result<(), String> {
    let Some(server) = &manifest.server else {
        return Ok(());
    };
    if manifest.min_engine_version.unwrap_or(0) < SERVER_ENGINE_VERSION {
        return Err(format!(
            "the manifest has a [server] table but min_engine_version is below \
             {SERVER_ENGINE_VERSION}"
        ));
    }
    let subcommand = &server.subcommand;
    if subcommand.trim().is_empty() || subcommand.chars().any(char::is_whitespace) {
        return Err(format!("[server] subcommand {subcommand:?} is not one word"));
    }
    if server.remedy.trim().is_empty() {
        return Err("[server] remedy must say what a person can do".to_string());
    }
    Ok(())
}

/// An own process is matched by the basename of a process's argv[0], so a name is one whole word.
fn validate_own_processes(manifest: &RawManifest) -> Result<(), String> {
    if manifest.helpers.is_some() {
        return Err("helpers was renamed to own_processes; use own_processes instead".to_string());
    }
    if manifest.own_processes.is_empty() {
        return Ok(());
    }
    if manifest.min_engine_version.unwrap_or(0) < OWN_PROCESSES_ENGINE_VERSION {
        return Err(format!(
            "own_processes needs min_engine_version {OWN_PROCESSES_ENGINE_VERSION} or later"
        ));
    }
    if let Some(bad) = manifest.own_processes.iter().find(|name| {
        name.trim().is_empty()
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_whitespace)
    }) {
        return Err(format!("own_processes holds {bad:?}, which is not a program's name"));
    }
    Ok(())
}

/// An own argument is compared with one word of a process's arguments.
fn validate_own_arguments(manifest: &RawManifest) -> Result<(), String> {
    if manifest.own_arguments.is_empty() {
        return Ok(());
    }
    if manifest.min_engine_version.unwrap_or(0) < OWN_ARGUMENTS_ENGINE_VERSION {
        return Err(format!(
            "own_arguments needs min_engine_version {OWN_ARGUMENTS_ENGINE_VERSION} or later"
        ));
    }
    if let Some(bad) = manifest
        .own_arguments
        .iter()
        .find(|argument| argument.is_empty() || argument.chars().any(char::is_whitespace))
    {
        return Err(format!("own_arguments holds {bad:?}, which is not one argument"));
    }
    Ok(())
}

/// A rename is typed as one line and sent with one Return, so it holds the name and nothing that
/// would act as a key on its own.
fn validate_session(manifest: &RawManifest, session: &RawSession) -> Result<(), String> {
    if session.wake.is_some() {
        return Err(
            "[session] wake was removed; declare [wake_socket] in adapter.toml instead".to_string()
        );
    }
    if session.image_paste && manifest.min_engine_version.unwrap_or(0) < 18 {
        return Err("[session] image_paste needs min_engine_version 18 or later".into());
    }
    if manifest.min_engine_version.unwrap_or(0) < SESSION_ENGINE_VERSION {
        return Err(format!(
            "the manifest has a [session] table but min_engine_version is below \
             {SESSION_ENGINE_VERSION}"
        ));
    }
    if let Some(compact) = &session.compact {
        validate_compact(manifest, compact)?;
    }
    if let Some(clear) = &session.clear {
        validate_clear(manifest, clear)?;
    }
    if session.wakes_when_jobs_end
        && manifest.min_engine_version.unwrap_or(0) < JOBS_WAKE_ENGINE_VERSION
    {
        return Err(format!(
            "[session] wakes_when_jobs_end needs min_engine_version {JOBS_WAKE_ENGINE_VERSION} or \
             later"
        ));
    }
    validate_resume(manifest, session)?;
    let Some(rename) = &session.rename else { return Ok(()) };
    if !rename.contains(NAME_PLACEHOLDER) {
        return Err(format!(
            "[session] rename does not say where the name goes: {NAME_PLACEHOLDER}"
        ));
    }
    if rename.chars().any(char::is_control) {
        return Err("[session] rename holds a control character".to_string());
    }
    Ok(())
}

/// A resume is a program and its arguments, run through the pane's shell with each word quoted:
/// the session's id fills one whole argument, and the arguments carried fill one place, so both
/// are somewhere exactly once. The flag lists mean nothing without the command.
fn validate_resume(manifest: &RawManifest, session: &RawSession) -> Result<(), String> {
    let flags = || {
        session
            .resume_drops
            .iter()
            .chain(&session.resume_values)
            .chain(&session.resume_keeps)
            .chain(&session.resume_files)
    };
    let Some(resume) = &session.resume else {
        if flags().next().is_some() {
            return Err("[session] resume_drops, resume_values, resume_keeps and resume_files \
                        need a resume"
                .to_string());
        }
        return Ok(());
    };
    if manifest.min_engine_version.unwrap_or(0) < RESUME_ENGINE_VERSION {
        return Err(format!(
            "[session] resume needs min_engine_version {RESUME_ENGINE_VERSION} or later"
        ));
    }
    if !session.resume_files.is_empty()
        && manifest.min_engine_version.unwrap_or(0) < RESUME_FILES_ENGINE_VERSION
    {
        return Err(format!(
            "[session] resume_files needs min_engine_version {RESUME_FILES_ENGINE_VERSION} or later"
        ));
    }
    if !session.resume_keeps.is_empty()
        && manifest.min_engine_version.unwrap_or(0) < KEEPS_ENGINE_VERSION
    {
        return Err(format!(
            "[session] resume_keeps needs min_engine_version {KEEPS_ENGINE_VERSION} or later"
        ));
    }
    let arguments = if manifest.min_engine_version.unwrap_or(0) < KEEPS_ENGINE_VERSION {
        resume::Arguments::Required
    } else {
        resume::Arguments::Optional
    };
    if let Some(fault) = resume::command_fault(resume, arguments) {
        return Err(format!("[session] resume {fault}"));
    }
    if flags().any(|word| word.chars().any(char::is_control)) {
        return Err("[session] resume holds a control character".to_string());
    }
    if let Some(flag) = flags().find(|flag| !flag.starts_with('-')) {
        return Err(format!(
            "[session] resume_drops, resume_values, resume_keeps and resume_files hold flags, and \
             {flag} is not one"
        ));
    }
    Ok(())
}

/// A compaction is typed as one line and sent with one Return, as a rename is.
fn validate_compact(manifest: &RawManifest, compact: &str) -> Result<(), String> {
    if manifest.min_engine_version.unwrap_or(0) < COMPACT_ENGINE_VERSION {
        return Err(format!(
            "[session] compact needs min_engine_version {COMPACT_ENGINE_VERSION} or later"
        ));
    }
    if compact.replace(FOCUS_PLACEHOLDER, "").trim().is_empty() {
        return Err("[session] compact types nothing".to_string());
    }
    if compact.chars().any(char::is_control) {
        return Err("[session] compact holds a control character".to_string());
    }
    if compact.contains(PASTED_FOCUS_PLACEHOLDER) {
        if manifest.min_engine_version.unwrap_or(0) < PASTED_FOCUS_ENGINE_VERSION {
            return Err(format!(
                "[session] compact uses {PASTED_FOCUS_PLACEHOLDER}, which needs \
                 min_engine_version {PASTED_FOCUS_ENGINE_VERSION} or later"
            ));
        }
        let prefix = compact.trim().strip_suffix(PASTED_FOCUS_PLACEHOLDER);
        if prefix.is_none_or(|prefix| {
            prefix.trim().is_empty()
                || prefix.contains(PASTED_FOCUS_PLACEHOLDER)
                || prefix.contains(FOCUS_PLACEHOLDER)
        }) {
            return Err(format!(
                "[session] compact must put one {PASTED_FOCUS_PLACEHOLDER} after a literal command"
            ));
        }
    }
    Ok(())
}

/// A clear is typed as one line and sent with one Return, as a compaction is, and takes nothing.
fn validate_clear(manifest: &RawManifest, clear: &str) -> Result<(), String> {
    if manifest.min_engine_version.unwrap_or(0) < CLEAR_ENGINE_VERSION {
        return Err(format!(
            "[session] clear needs min_engine_version {CLEAR_ENGINE_VERSION} or later"
        ));
    }
    if clear.trim().is_empty() {
        return Err("[session] clear types nothing".to_string());
    }
    if clear.chars().any(char::is_control) {
        return Err("[session] clear holds a control character".to_string());
    }
    Ok(())
}

/// An engine before 7 does not know `current_prompt`, nor one before 9 `bar_prompt`, so a
/// manifest using either says it needs the engine that does.
fn validate_legacy_prompt_region(
    manifest: &RawManifest,
    rule: &RawRule,
    name: &str,
) -> Result<(), String> {
    let name = name.trim();
    let needs = match name {
        "current_prompt" => CURRENT_PROMPT_ENGINE_VERSION,
        "bar_prompt" => BAR_PROMPT_ENGINE_VERSION,
        _ => return Ok(()),
    };
    if manifest.min_engine_version.unwrap_or(0) < needs {
        return Err(format!(
            "rule {} uses {name} but min_engine_version is below {needs}",
            rule.id
        ));
    }
    Ok(())
}

/// A prompt is read off the screen, and only a rule that says the agent is idle, or at work
/// and taking what is typed into its turn, can say where it is.
fn validate_prompt(
    manifest: &RawManifest,
    rule: &RawRule,
    region: Region,
    regions: &Definitions,
) -> Result<(), String> {
    let engine = manifest.min_engine_version.unwrap_or(0);
    if rule.prompt.is_none() {
        return Err(format!(
            "rule {} uses prompt_region, prompt_margin or prompt_placeholder without prompt",
            rule.id
        ));
    }
    if engine < PROMPT_ENGINE_VERSION {
        return Err(format!(
            "rule {} uses prompt but min_engine_version is below {PROMPT_ENGINE_VERSION}",
            rule.id
        ));
    }
    let at_work = rule.state == Some(RawState::Working);
    if !(rule.state == Some(RawState::Idle) || at_work) || rule.skip_state_update {
        return Err(format!(
            "rule {} uses prompt without state = \"idle\" or \"working\"",
            rule.id
        ));
    }
    if (at_work || rule.prompt_region.is_some()) && engine < PROMPT_AT_WORK_ENGINE_VERSION {
        return Err(format!(
            "rule {} uses prompt at work or prompt_region but min_engine_version is below \
             {PROMPT_AT_WORK_ENGINE_VERSION}",
            rule.id
        ));
    }
    let read_in = match &rule.prompt_region {
        Some(text) => {
            let region = Region::parse(text, regions).ok_or_else(|| {
                format!("rule {} uses invalid prompt_region: {}", rule.id, text.trim())
            })?;
            validate_legacy_prompt_region(manifest, rule, text)?;
            region
        }
        None => region,
    };
    if (rule.prompt_margin.is_some() || rule.prompt_placeholder.is_some())
        && engine < BAR_PROMPT_ENGINE_VERSION
    {
        return Err(format!(
            "rule {} uses prompt_margin or prompt_placeholder but min_engine_version is below \
             {BAR_PROMPT_ENGINE_VERSION}",
            rule.id
        ));
    }
    if matches!(read_in, Region::OscTitle | Region::OscProgress) {
        return Err(format!(
            "rule {} reads its prompt from a region that is not the screen",
            rule.id
        ));
    }
    Ok(())
}

#[derive(Default)]
struct Complexity {
    total_gates: usize,
    total_matchers: usize,
}

fn validate_gate(
    gate: &RawGate,
    context: &str,
    depth: usize,
    complexity: &mut Complexity,
) -> Result<(), String> {
    if depth > MAX_GATE_DEPTH {
        return Err(format!("{context} exceeds max gate depth {MAX_GATE_DEPTH}"));
    }
    count_gate(complexity)?;
    validate_matcher_limits(gate, context, complexity)?;
    if !gate.has_positive_matcher() {
        return Err(format!("{context} must contain a positive matcher"));
    }
    validate_regex_patterns(&gate.regex, context, "regex")?;
    validate_regex_patterns(&gate.line_regex, context, "line_regex")?;
    for nested in &gate.all {
        validate_gate(nested, "all gate", depth + 1, complexity)?;
    }
    for nested in &gate.any {
        validate_gate(nested, "any gate", depth + 1, complexity)?;
    }
    for nested in &gate.not_gate {
        if !nested.has_any_matcher() {
            return Err(format!("{context} contains an empty not gate"));
        }
        validate_not_gate(nested, depth + 1, complexity)?;
    }
    Ok(())
}

/// A `not` gate may hold only further `not`s, which a positive gate may not.
fn validate_not_gate(
    gate: &RawGate,
    depth: usize,
    complexity: &mut Complexity,
) -> Result<(), String> {
    if depth > MAX_GATE_DEPTH {
        return Err(format!("not gate exceeds max gate depth {MAX_GATE_DEPTH}"));
    }
    count_gate(complexity)?;
    validate_matcher_limits(gate, "not gate", complexity)?;
    if !gate.has_any_matcher() {
        return Err("not gate must contain a matcher".to_string());
    }
    validate_regex_patterns(&gate.regex, "not gate", "regex")?;
    validate_regex_patterns(&gate.line_regex, "not gate", "line_regex")?;
    for nested in &gate.all {
        validate_gate(nested, "not all gate", depth + 1, complexity)?;
    }
    for nested in &gate.any {
        validate_gate(nested, "not any gate", depth + 1, complexity)?;
    }
    for nested in &gate.not_gate {
        validate_not_gate(nested, depth + 1, complexity)?;
    }
    Ok(())
}

fn count_gate(complexity: &mut Complexity) -> Result<(), String> {
    complexity.total_gates += 1;
    if complexity.total_gates > MAX_TOTAL_GATES {
        return Err(format!("manifest exceeds max gate count {MAX_TOTAL_GATES}"));
    }
    Ok(())
}

fn validate_matcher_limits(
    gate: &RawGate,
    context: &str,
    complexity: &mut Complexity,
) -> Result<(), String> {
    let matcher_count = gate.contains.len() + gate.regex.len() + gate.line_regex.len();
    if matcher_count > MAX_MATCHERS_PER_GATE {
        return Err(format!(
            "{context} has {matcher_count} direct matchers, max is {MAX_MATCHERS_PER_GATE}"
        ));
    }
    complexity.total_matchers += matcher_count;
    if complexity.total_matchers > MAX_TOTAL_MATCHERS {
        return Err(format!("manifest exceeds max matcher count {MAX_TOTAL_MATCHERS}"));
    }
    if gate
        .contains
        .iter()
        .chain(&gate.regex)
        .chain(&gate.line_regex)
        .any(|value| value.chars().count() > MAX_MATCHER_CHARS)
    {
        return Err(format!("{context} matcher exceeds max length {MAX_MATCHER_CHARS}"));
    }
    Ok(())
}

fn validate_regex_patterns(patterns: &[String], context: &str, field: &str) -> Result<(), String> {
    for pattern in patterns {
        Regex::new(pattern).map_err(|error| {
            format!("{context} contains invalid {field} pattern {pattern:?}: {error}")
        })?;
    }
    Ok(())
}

impl RawGate {
    fn has_positive_matcher(&self) -> bool {
        !self.contains.is_empty()
            || !self.regex.is_empty()
            || !self.line_regex.is_empty()
            || !self.all.is_empty()
            || !self.any.is_empty()
    }

    fn has_any_matcher(&self) -> bool {
        self.has_positive_matcher() || !self.not_gate.is_empty()
    }
}

fn compile(raw: RawManifest, regions: Definitions) -> Result<Manifest, String> {
    let rules =
        raw.rules
            .into_iter()
            .map(|rule| {
                let gate = compile_gate(&rule.gate())
                    .map_err(|error| format!("rule {} could not be compiled: {error}", rule.id))?;
                let region = Region::parse(&rule.region, &regions).ok_or_else(|| {
                    format!("rule {} uses invalid region: {}", rule.id, rule.region)
                })?;
                let state = rule.state.map_or(State::Unknown, State::from);
                let prompt =
                    rule.prompt.as_deref().map(Regex::new).transpose().map_err(|error| {
                        format!("rule {} has an invalid prompt: {error}", rule.id)
                    })?;
                let prompt_region = rule
                    .prompt_region
                    .as_deref()
                    .map(|text| {
                        Region::parse(text, &regions).ok_or_else(|| {
                            format!("rule {} uses invalid prompt_region: {text}", rule.id)
                        })
                    })
                    .transpose()?;
                let pattern = |text: &Option<String>, key: &str| {
                    text.as_deref()
                        .map(Regex::new)
                        .transpose()
                        .map_err(|error| format!("rule {} has an invalid {key}: {error}", rule.id))
                };
                let prompt_margin = pattern(&rule.prompt_margin, "prompt_margin")?;
                let prompt_placeholder = pattern(&rule.prompt_placeholder, "prompt_placeholder")?;
                Ok(Rule {
                    prompt,
                    compaction_queue: rule.compaction_queue,
                    region_name: rule.region.trim().to_string(),
                    prompt_region_name: rule
                        .prompt_region
                        .as_deref()
                        .map(|text| text.trim().to_string()),
                    prompt_region,
                    prompt_margin,
                    prompt_placeholder,
                    state,
                    priority: rule.priority,
                    region,
                    visible: match state {
                        State::Idle => rule.visible_idle,
                        State::Blocked => rule.visible_blocker,
                        State::Working => rule.visible_working,
                        State::Unknown => false,
                    },
                    skip_state_update: rule.skip_state_update,
                    gate,
                    shows: rule.shows,
                    waiting: rule.waiting,
                    id: rule.id,
                })
            })
            .collect::<Result<_, String>>()?;
    Ok(Manifest {
        id: raw.id,
        version: raw.version,
        aliases: raw.aliases,
        script_paths: raw.script_paths,
        own_processes: raw.own_processes,
        own_arguments: raw.own_arguments,
        defer_idle_while_working: raw.defer_idle_while_working,
        trust_osc_7501: raw.trust_osc_7501,
        server: raw
            .server
            .map(|server| Server { subcommand: server.subcommand, remedy: server.remedy }),
        regions,
        rules,
        rename: raw.session.as_ref().and_then(|session| session.rename.clone()),
        compact: raw.session.as_ref().and_then(|session| session.compact.clone()),
        clear: raw.session.as_ref().and_then(|session| session.clear.clone()),
        wakes_when_jobs_end: raw
            .session
            .as_ref()
            .is_some_and(|session| session.wakes_when_jobs_end),
        image_paste: raw.session.as_ref().is_some_and(|session| session.image_paste),
        resume: raw.session.as_ref().and_then(|session| {
            Some(resume::Spelling {
                command: session.resume.clone()?,
                drops: session.resume_drops.clone(),
                values: session.resume_values.clone(),
                keeps: session.resume_keeps.clone(),
                files: session.resume_files.clone(),
            })
        }),
    })
}

fn compile_gate(gate: &RawGate) -> Result<Gate, String> {
    let compile_all =
        |gates: &[RawGate]| gates.iter().map(compile_gate).collect::<Result<Vec<_>, _>>();
    let compile_regex = |patterns: &[String]| {
        patterns
            .iter()
            .map(|pattern| Regex::new(pattern).map_err(|error| error.to_string()))
            .collect::<Result<Vec<_>, _>>()
    };
    Ok(Gate {
        all: compile_all(&gate.all)?,
        any: compile_all(&gate.any)?,
        not: compile_all(&gate.not_gate)?,
        contains: gate.contains.iter().map(|needle| needle.to_lowercase()).collect(),
        regex: compile_regex(&gate.regex)?,
        line_regex: compile_regex(&gate.line_regex)?,
    })
}

#[cfg(test)]
mod tests;
