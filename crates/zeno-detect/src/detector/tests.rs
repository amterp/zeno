//! The first half is herdr v0.8.0's own tests of these decisions, from `src/pane.rs` and
//! `src/pane/agent_detection.rs` (Apache-2.0), minus those of what was not ported. The second
//! drives whole ticks over a pane and processes of the test's making, with time passed in.

// The subtractions are of constants a millisecond apart, or of an instant from a later one.
#![allow(clippy::unchecked_time_subtraction)]

use super::*;
use crate::process::{Job, Process};

// Marked again for the check that no crate names a harness, which reads each file alone.
#[cfg(test)]
mod ended_turn;

impl std::ops::Sub for Moment {
    type Output = Duration;

    fn sub(self, earlier: Moment) -> Duration {
        self.saturating_duration_since(earlier)
    }
}

fn a_moment() -> Moment {
    Moment::at(Instant::now())
}

fn publish_state(state: State) -> PublishState {
    PublishState { state, visible: false }
}

fn claude() -> Agent {
    Agent::new("claude")
}

// ---- herdr's decision tests ----

#[test]
fn foreground_shell_reports_process_exit_before_clearing_agent() {
    let codex = Agent::new("codex");
    assert_eq!(
        foreground_shell_agent_action(Some(&codex), None, true, false),
        ForegroundShellAgentAction::ReportProcessExit
    );
    assert_eq!(
        foreground_shell_agent_action(Some(&codex), None, true, true),
        ForegroundShellAgentAction::ClearAgent
    );
}

#[test]
fn same_agent_after_reported_exit_is_a_replacement_process() {
    let pi = Agent::new("pi");
    assert_eq!(
        foreground_shell_agent_action(Some(&pi), Some(&pi), false, true),
        ForegroundShellAgentAction::ReportReplacementProcess
    );
}

#[test]
fn unknown_non_shell_foreground_job_is_not_immediate_clear_signal() {
    assert_eq!(
        foreground_shell_agent_action(Some(&claude()), None, false, false),
        ForegroundShellAgentAction::ObserveProbe
    );
}

#[test]
fn reported_process_exit_clears_before_unknown_foreground_probe() {
    assert_eq!(
        foreground_shell_agent_action(Some(&claude()), None, false, true),
        ForegroundShellAgentAction::ClearAgent
    );
}

#[test]
fn foreground_agent_job_is_not_clear_signal() {
    assert_eq!(
        foreground_shell_agent_action(Some(&claude()), Some(&Agent::new("opencode")), true, false),
        ForegroundShellAgentAction::ObserveProbe
    );
}

fn probe_input() -> ProbeInput {
    ProbeInput {
        identified: false,
        foreground_group: Some(42),
        last_foreground_group: Some(42),
        has_process_probe: true,
        acquisition_age: None,
        pending_foreground_shell_clear: false,
        elapsed_since_process_check: Duration::from_secs(1),
        agent_recheck: PROCESS_RECHECK_IDENTIFIED,
        changed_since_process_check: false,
    }
}

#[test]
fn unchanged_unidentified_foreground_group_skips_full_process_probe() {
    assert!(!should_probe_foreground_job(probe_input()));
}

#[test]
fn unidentified_foreground_group_change_runs_full_process_probe() {
    assert!(should_probe_foreground_job(ProbeInput {
        foreground_group: Some(43),
        ..probe_input()
    }));
}

#[test]
fn unidentified_pane_gets_initial_process_probe() {
    assert!(should_probe_foreground_job(ProbeInput { has_process_probe: false, ..probe_input() }));
}

#[test]
fn stable_unidentified_foreground_group_has_no_safety_process_probe() {
    assert!(!should_probe_foreground_job(ProbeInput {
        elapsed_since_process_check: PROCESS_RECHECK_MISSING_FOREGROUND_GROUP,
        ..probe_input()
    }));
}

#[test]
fn unidentified_pane_without_foreground_group_uses_safety_process_probe() {
    let no_group =
        ProbeInput { foreground_group: None, last_foreground_group: None, ..probe_input() };
    assert!(!should_probe_foreground_job(no_group));
    assert!(should_probe_foreground_job(ProbeInput {
        elapsed_since_process_check: PROCESS_RECHECK_MISSING_FOREGROUND_GROUP,
        ..no_group
    }));
}

#[test]
fn unidentified_pane_probes_when_foreground_group_disappears() {
    assert!(should_probe_foreground_job(ProbeInput {
        foreground_group: None,
        last_foreground_group: Some(42),
        ..probe_input()
    }));
}

#[test]
fn inferred_group_does_not_trigger_a_probe_on_every_tick() {
    let tracked = process_group_for_change_tracking(None, Some(300));
    assert_eq!(tracked, None);
    assert!(!should_probe_foreground_job(ProbeInput {
        identified: true,
        foreground_group: None,
        last_foreground_group: tracked,
        elapsed_since_process_check: Duration::from_millis(300),
        ..probe_input()
    }));
}

#[test]
fn pending_shell_clear_forces_a_process_probe() {
    assert!(should_probe_foreground_job(ProbeInput {
        identified: true,
        pending_foreground_shell_clear: true,
        ..probe_input()
    }));
}

#[test]
fn acquisition_window_catches_delayed_same_group_wrapper_startup() {
    let acquiring = |age, elapsed| {
        should_probe_foreground_job(ProbeInput {
            acquisition_age: Some(age),
            elapsed_since_process_check: elapsed,
            ..probe_input()
        })
    };
    let fast = Duration::from_millis(1250);
    assert!(!acquiring(fast, PROCESS_ACQUISITION_FAST_RECHECK - Duration::from_millis(1)));
    assert!(acquiring(fast, PROCESS_ACQUISITION_FAST_RECHECK));
    assert!(acquiring(Duration::from_secs(5), PROCESS_ACQUISITION_SLOW_RECHECK));
    assert!(!acquiring(
        PROCESS_ACQUISITION_WINDOW + Duration::from_millis(1),
        PROCESS_ACQUISITION_SLOW_RECHECK
    ));
}

#[test]
fn content_change_starts_bounded_unidentified_acquisition_window() {
    let now = Instant::now();
    let (mut started, mut last_change) = (None, None);
    sync_content_change_acquisition(false, false, true, now, &mut started, &mut last_change);
    assert_eq!((started, last_change), (Some(now), Some(now)));

    let later = now + Duration::from_secs(1);
    sync_content_change_acquisition(false, false, true, later, &mut started, &mut last_change);
    assert_eq!(started, Some(now), "changed frames should not refresh the acquisition window");
    assert_eq!(last_change, Some(later));

    let quiet = later + PROCESS_ACQUISITION_WINDOW + PROCESS_ACQUISITION_IDLE_RESET;
    sync_content_change_acquisition(false, false, false, quiet, &mut started, &mut last_change);
    assert_eq!((started, last_change), (None, None));

    let burst = quiet + Duration::from_secs(1);
    sync_content_change_acquisition(false, false, true, burst, &mut started, &mut last_change);
    assert_eq!((started, last_change), (Some(burst), Some(burst)));
}

#[test]
fn content_change_does_not_start_acquisition_when_process_probe_has_other_signal() {
    let now = Instant::now();
    for (identified, group_changed) in [(true, false), (false, true)] {
        let (mut started, mut last_change) = (None, None);
        sync_content_change_acquisition(
            identified,
            group_changed,
            true,
            now,
            &mut started,
            &mut last_change,
        );
        assert_eq!((started, last_change), (None, None));
    }
}

#[test]
fn content_change_restarts_stale_process_group_acquisition_window() {
    let now = Instant::now() + PROCESS_ACQUISITION_WINDOW * 2;
    let mut started = Some(now - PROCESS_ACQUISITION_WINDOW - Duration::from_millis(1));
    let mut last_change = None;
    sync_content_change_acquisition(false, false, true, now, &mut started, &mut last_change);
    assert_eq!((started, last_change), (Some(now), Some(now)));
}

#[test]
fn identified_agent_uses_shorter_safety_process_probe() {
    let identified = |elapsed| {
        should_probe_foreground_job(ProbeInput {
            identified: true,
            elapsed_since_process_check: elapsed,
            ..probe_input()
        })
    };
    assert!(!identified(PROCESS_RECHECK_IDENTIFIED - Duration::from_millis(1)));
    assert!(identified(PROCESS_RECHECK_IDENTIFIED));
}

#[test]
fn identified_agent_probes_when_foreground_group_disappears() {
    assert!(should_probe_foreground_job(ProbeInput {
        identified: true,
        foreground_group: None,
        last_foreground_group: Some(42),
        elapsed_since_process_check: PROCESS_RECHECK_IDENTIFIED - Duration::from_millis(1),
        ..probe_input()
    }));
}

#[test]
fn stable_missing_foreground_group_uses_safety_process_probe() {
    let no_group = |elapsed| {
        should_probe_foreground_job(ProbeInput {
            identified: true,
            foreground_group: None,
            last_foreground_group: None,
            elapsed_since_process_check: elapsed,
            ..probe_input()
        })
    };
    assert!(!no_group(PROCESS_RECHECK_IDENTIFIED - Duration::from_millis(1)));
    assert!(no_group(PROCESS_RECHECK_IDENTIFIED));
}

#[test]
fn transient_process_miss_keeps_current_agent_detected() {
    let mut presence = Presence { current: Some(Agent::new("pi")), consecutive_misses: 0 };
    assert!(!presence.observe(None), "one miss should not clear the detected agent");
    assert_eq!(presence.current, Some(Agent::new("pi")));
}

#[test]
fn agent_only_clears_after_confirmation_misses() {
    let mut presence = Presence { current: Some(Agent::new("pi")), consecutive_misses: 0 };
    for attempt in 1..AGENT_MISS_CONFIRMATION_ATTEMPTS {
        assert!(!presence.observe(None), "miss {attempt} should stay in the confirmation window");
        assert_eq!(presence.current, Some(Agent::new("pi")));
    }
    assert!(presence.observe(None), "the last confirmation miss should clear the agent");
    assert_eq!(presence.current, None);
}

fn screen_read(state: State, content_seq: u64) -> ScreenReadInput {
    ScreenReadInput {
        state,
        identified: true,
        pending_idle_active: false,
        agent_changed: false,
        process_exited: false,
        content_seq: Some(content_seq),
        last_screen_scan_content_seq: Some(10),
    }
}

#[test]
fn screen_read_skips_unchanged_idle_bottom_buffer() {
    assert!(should_skip_screen_read(screen_read(State::Idle, 10)));
}

#[test]
fn screen_read_reads_when_idle_bottom_buffer_changes() {
    assert!(!should_skip_screen_read(screen_read(State::Idle, 11)));
}

#[test]
fn screen_read_reads_for_transitions_and_missing_agent() {
    for input in [
        ScreenReadInput { pending_idle_active: true, ..screen_read(State::Idle, 10) },
        ScreenReadInput { agent_changed: true, ..screen_read(State::Idle, 10) },
        ScreenReadInput { process_exited: true, ..screen_read(State::Idle, 10) },
        ScreenReadInput { identified: false, ..screen_read(State::Idle, 10) },
        screen_read(State::Working, 10),
    ] {
        assert!(!should_skip_screen_read(input), "{input:?}");
    }
}

#[test]
fn pending_idle_holds_working_to_plain_idle_until_confirmed() {
    let now = a_moment();
    let (previous, next) = (publish_state(State::Working), publish_state(State::Idle));
    let mut pending = PendingIdle::default();
    for recheck in 0..3 {
        assert!(pending.should_hold_working_to_idle(
            previous,
            next,
            false,
            false,
            now + PENDING_IDLE_RECHECK * recheck
        ));
    }
    assert!(!pending.should_hold_working_to_idle(
        previous,
        next,
        false,
        false,
        now + PENDING_IDLE_RECHECK * 3
    ));
}

#[test]
fn pending_idle_is_released_by_its_cap_whatever_the_count() {
    let now = a_moment();
    let (previous, next) = (publish_state(State::Working), publish_state(State::Idle));
    let mut pending = PendingIdle::default();
    assert!(pending.should_hold_working_to_idle(previous, next, false, false, now));
    assert!(!pending.should_hold_working_to_idle(
        previous,
        next,
        false,
        false,
        now + PENDING_IDLE_CAP
    ));
}

#[test]
fn visible_idle_bypasses_plain_idle_hold() {
    let mut pending = PendingIdle::default();
    let next = PublishState { state: State::Idle, visible: true };
    assert!(!pending.should_hold_working_to_idle(
        publish_state(State::Working),
        next,
        false,
        false,
        a_moment()
    ));
}

#[test]
fn transition_decision_publishes_next_for_visible_blocker() {
    let blocked = PublishState { state: State::Blocked, visible: true };
    assert!(decide_transition(
        publish_state(State::Idle),
        blocked,
        false,
        false,
        a_moment(),
        &mut PendingIdle::default()
    ));
}

#[test]
fn nothing_new_is_not_published() {
    assert!(!decide_transition(
        publish_state(State::Working),
        publish_state(State::Working),
        false,
        false,
        a_moment(),
        &mut PendingIdle::default()
    ));
}

// ---- whole ticks ----

const SHELL: u32 = 100;
const AGENT_GROUP: u32 = 200;

#[derive(Debug, Default)]
struct FakePane {
    group: Option<u32>,
    content_seq: u64,
    input_at: Option<Moment>,
    screen: String,
    /// The screen less what nobody typed, when that differs from `screen`.
    typed: Option<String>,
    title: String,
    title_writes: u64,
    progress: String,
    screen_reads: usize,
    /// What the pane draws between a read of its text and the next read of its cells.
    drawn_before_cells: Option<String>,
}

impl FakePane {
    fn set_title(&mut self, title: &str) {
        self.title = title.to_string();
        self.title_writes += 1;
    }
}

impl Pane for FakePane {
    fn foreground_group(&self) -> Option<u32> {
        self.group
    }
    fn content_seq(&self) -> u64 {
        self.content_seq
    }
    fn input_at(&self) -> Option<Moment> {
        self.input_at
    }
    fn screen_text(&mut self) -> String {
        self.screen_reads += 1;
        self.screen.clone()
    }
    fn drawn_and_typed(&mut self) -> (String, String) {
        if let Some(screen) = self.drawn_before_cells.take() {
            self.screen = screen;
            self.typed = None;
            self.content_seq += 1;
        }
        let typed = self.typed.as_ref().unwrap_or(&self.screen);
        (self.screen.clone(), typed.clone())
    }
    fn title(&self) -> String {
        self.title.clone()
    }
    fn title_writes(&self) -> u64 {
        self.title_writes
    }
    fn progress(&self) -> String {
        self.progress.clone()
    }
    fn agent_changed(&mut self) {
        self.progress.clear();
    }
}

/// The shell's group holds the shell; the agent's holds whatever `agent` names.
#[derive(Debug)]
struct FakeProcesses {
    agent: &'static str,
}

impl FakeProcesses {
    fn job(&self, group: u32) -> Option<Job> {
        let (pid, name) = match group {
            SHELL => (SHELL, "zsh"),
            AGENT_GROUP => (AGENT_GROUP, self.agent),
            _ => return None,
        };
        Some(Job {
            group,
            processes: vec![Process {
                pid,
                parent: None,
                name: name.into(),
                argv0: None,
                argv: None,
            }],
        })
    }
}

impl Processes for FakeProcesses {
    fn leader(&self, group: u32) -> Option<Job> {
        self.job(group)
    }
    fn job(&self, _shell: u32, group: u32) -> Option<Job> {
        FakeProcesses::job(self, group)
    }
    fn agent_hint(&self, _pid: u32) -> Option<String> {
        None
    }
}

/// Claude's rules replaced by markers a test can paint.
const MANIFEST: &str = r#"
id = "claude"
version = "9999.1"
min_engine_version = 1

[[rules]]
id = "title_working"
state = "working"
priority = 20
region = "osc_title"
visible_working = true
regex = ['^[\x{2800}-\x{28FF}] ']

[[rules]]
id = "busy"
state = "working"
priority = 10
contains = ["busy"]

[[rules]]
id = "prompt"
state = "idle"
priority = 10
visible_idle = true
contains = ["ready>"]

[[rules]]
id = "ask"
state = "blocked"
priority = 30
visible_blocker = true
contains = ["allow?"]

[[rules]]
id = "viewer"
state = "unknown"
priority = 40
skip_state_update = true
contains = ["transcript"]
"#;

struct Run {
    detector: Detector,
    pane: FakePane,
    processes: FakeProcesses,
    manifests: Manifests,
    now: Moment,
    machine: Instant,
    next: Duration,
}

impl Run {
    /// A pane whose shell is at its prompt.
    fn new() -> Run {
        Run::with_manifest(MANIFEST)
    }

    fn with_manifest(manifest: &str) -> Run {
        let (manifests, warnings) = Manifests::load(&crate::Sources {
            app: &[("claude.toml".into(), manifest.into())],
            ..crate::Sources::default()
        });
        assert_eq!(warnings, []);
        let machine = Instant::now();
        Run {
            detector: Detector::new(SHELL, machine),
            pane: FakePane { group: Some(SHELL), ..FakePane::default() },
            processes: FakeProcesses { agent: "claude" },
            manifests,
            now: Moment::at(machine),
            machine,
            next: Detector::FIRST_TICK,
        }
    }

    fn pass(&mut self, by: Duration) {
        self.now = self.now + by;
        self.machine += by;
    }

    /// What the detector says once the time it asked for has passed.
    fn ticked(&mut self) -> Tick {
        self.pass(self.next);
        self.look()
    }

    fn look(&mut self) -> Tick {
        let tick = self.detector.tick(
            self.now,
            self.machine,
            &mut self.pane,
            &self.processes,
            &self.manifests,
        );
        self.next = tick.next;
        tick
    }

    fn tick(&mut self) -> Option<Publication> {
        self.ticked().publication
    }

    /// Ticks through a newly blocked pane's [`DIALOG_SETTLE`], asserting that the first tick
    /// publishes nothing, and returns what is published once it has passed.
    fn tick_past_settling(&mut self) -> Option<Publication> {
        assert_eq!(self.tick(), None, "a newly blocked pane is published only once it settles");
        let start = self.now;
        let settled = self.until_published(DIALOG_SETTLE).map(|(_, publication)| publication);
        assert!(self.now - start <= DIALOG_SETTLE);
        settled
    }

    /// Ticks until something is published, or the time runs out.
    fn until_published(&mut self, within: Duration) -> Option<(Duration, Publication)> {
        let start = self.now;
        while self.now - start < within {
            if let Some(publication) = self.tick() {
                return Some((self.now - start, publication));
            }
        }
        None
    }

    fn paint(&mut self, screen: &str) {
        self.pane.screen = screen.to_string();
        self.pane.content_seq += 1;
    }

    /// Starts claude in the pane and waits out its grace.
    fn start_agent(&mut self) {
        self.pane.group = Some(AGENT_GROUP);
        assert_eq!(self.tick(), Some(published(Some(claude()), State::Unknown)));
        self.settle();
    }

    /// Ticks through the startup grace, asserting nothing is published during it.
    fn settle(&mut self) {
        let start = self.now;
        while self.detector.startup_grace_until.is_some() {
            assert_eq!(self.tick(), None, "nothing is published during the grace");
        }
        assert!(self.now - start >= STARTUP_GRACE);
    }
}

fn published(agent: Option<Agent>, state: State) -> Publication {
    Publication {
        source: if agent.is_none() || state == State::Unknown {
            StateSource::Process
        } else {
            StateSource::Screen
        },
        agent,
        state,
        reported: false,
        unreadable: false,
        waiting: None,
        prompt_covered_by: None,
        answering: false,
    }
}

fn process_state(agent: Option<Agent>, state: State) -> Publication {
    Publication { source: StateSource::Process, ..published(agent, state) }
}

#[test]
fn image_paste_requires_a_supported_composer_and_its_foreground_agent() {
    let manifest = MANIFEST
        .replace("min_engine_version = 1", "min_engine_version = 18\n[session]\nimage_paste = true")
        .replace("contains = [\"ready>\"]", "contains = [\"ready>\"]\nprompt = '^ready> ?'");
    let mut run = Run::with_manifest(&manifest);
    run.start_agent();
    run.paint("ready> a draft");
    run.until_published(Duration::from_secs(5)).unwrap();
    assert!(run.detector.image_paste_ready());

    for screen in ["ready> a draft\nallow?", "an editor with no composer", "transcript"] {
        run.paint(screen);
        run.tick();
        assert!(!run.detector.image_paste_ready(), "{screen}");
    }

    run.paint("ready> a draft");
    run.tick();
    assert!(run.detector.image_paste_ready());
    run.pane.group = Some(SHELL);
    run.tick();
    assert!(!run.detector.image_paste_ready());
}

#[test]
fn image_paste_is_opt_in_even_with_a_readable_prompt() {
    let manifest = MANIFEST
        .replace("min_engine_version = 1", "min_engine_version = 18")
        .replace("contains = [\"ready>\"]", "contains = [\"ready>\"]\nprompt = '^ready> ?'");
    let mut run = Run::with_manifest(&manifest);
    run.start_agent();
    run.paint("ready> ");
    run.until_published(Duration::from_secs(5)).unwrap();
    assert!(!run.detector.image_paste_ready());
}

#[test]
fn a_pane_with_no_agent_is_unknown_and_ticks_slowly() {
    let mut run = Run::new();
    assert_eq!(run.tick(), Some(published(None, State::Unknown)));
    assert_eq!(run.next, TICK_UNIDENTIFIED);
    assert_eq!(run.tick(), None);
}

#[test]
fn a_new_agent_is_unknown_at_once_and_its_screen_waits_out_the_grace() {
    let mut run = Run::new();
    run.tick();
    run.paint("busy");
    run.pane.group = Some(AGENT_GROUP);

    assert_eq!(run.tick(), Some(published(Some(claude()), State::Unknown)));
    assert_eq!(run.next, TICK_IDENTIFIED);
    let (after, publication) = run.until_published(Duration::from_secs(10)).unwrap();
    assert_eq!(publication, published(Some(claude()), State::Working));
    assert!(after > STARTUP_GRACE, "working was published {after:?} in, inside the grace");
}

/// The first probe of a pane can land after its command took the foreground but before it
/// exec'd: the job is still the shell's fork. The exec changes neither the group nor the screen,
/// so an agent that prints nothing at first is found only by probing that job again.
#[test]
fn an_agent_still_starting_when_first_probed_is_found_once_it_execs() {
    let mut run = Run::new();
    run.pane.group = Some(AGENT_GROUP);
    run.processes.agent = "zsh";
    let first = run.tick();
    assert!(first.as_ref().is_none_or(|publication| publication.agent.is_none()), "{first:?}");

    run.processes.agent = "claude";
    let found = run.until_published(Duration::from_secs(3));
    assert_eq!(found.map(|(_, publication)| publication.agent), Some(Some(claude())));
}

/// Claude Code's folder-trust dialog is on screen within a second of starting. Something waiting
/// for the agent to be idle or blocked must get blocked, never an idle from before the screen
/// counted.
#[test]
fn a_dialog_drawn_inside_the_grace_is_the_first_state_after_unknown() {
    let mut run = Run::new();
    run.tick();
    run.pane.group = Some(AGENT_GROUP);
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Unknown)));
    run.paint("allow?");

    let published_states = run.run_for(STARTUP_GRACE + Duration::from_secs(1), None);
    assert_eq!(published_states, [published(Some(claude()), State::Blocked)]);
}

#[test]
fn a_codex_that_has_not_drawn_stays_unknown_until_its_screen_is_recognized() {
    let mut run = Run::new();
    run.manifests = crate::manifests::shipped_in_checkout();
    run.processes.agent = "codex";
    run.tick();
    run.paint("shell startup lines\n$ codex");
    run.pane.group = Some(AGENT_GROUP);
    let codex = Some(Agent::new("codex"));
    assert_eq!(run.tick(), Some(published(codex.clone(), State::Unknown)));
    assert_eq!(run.run_for(Duration::from_mins(9), None), []);

    run.paint("Trust this folder?\n› 1. Trust and continue");
    assert_eq!(run.tick_past_settling(), Some(published(codex.clone(), State::Blocked)));
    run.paint("› ");
    assert_eq!(run.tick(), Some(published(codex.clone(), State::Idle)));
    run.paint("a later screen no rule recognizes");
    assert_eq!(run.run_for(Duration::from_secs(1), None), [process_state(codex, State::Idle)]);
}

#[test]
fn an_undrawn_agent_stays_unknown_across_takeover() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    assert_eq!(run.run_for(Duration::from_mins(9), None), []);
    let carried = run.detector.carried(run.now);
    run.detector = Detector::resumed(SHELL, carried, run.now, run.machine, 0);
    assert_eq!(run.run_for(Duration::from_mins(9), None), []);
    run.paint("ready>");
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Idle)));
}

#[test]
fn an_undrawn_agent_can_report_and_exit_without_a_screen_rule() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.report(State::Working);
    assert_eq!(run.tick(), Some(reported(State::Working)));
    assert_eq!(
        run.run_for(reporting::QUIET + Duration::from_secs(1), None),
        [published(Some(claude()), State::Unknown)]
    );
    run.report(State::Idle);
    assert_eq!(run.tick(), Some(reported(State::Idle)));
    run.pane.group = Some(SHELL);
    assert_eq!(run.tick(), Some(process_state(Some(claude()), State::Idle)));
    assert_eq!(run.tick(), Some(published(None, State::Unknown)));
}

#[test]
fn working_to_a_plain_idle_is_held_until_it_has_been_seen_four_times() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    assert_eq!(run.until_published(Duration::from_secs(1)).unwrap().1.state, State::Working);

    run.paint("nothing matches this");
    let held_from = run.now;
    let mut reads = 0;
    let publication = loop {
        let publication = run.tick();
        reads += 1;
        if publication.is_some() {
            break publication;
        }
        assert_eq!(run.next, PENDING_IDLE_RECHECK, "a held idle is rechecked quickly");
    };
    assert_eq!(publication, Some(process_state(Some(claude()), State::Idle)));
    assert_eq!(reads, 4, "seen once, then confirmed three times");
    assert!(run.now - held_from < PENDING_IDLE_CAP);
}

#[test]
fn a_visible_idle_or_a_blocker_is_published_at_once() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.until_published(Duration::from_secs(1)).unwrap();

    run.paint("ready>");
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Idle)));
    run.paint("allow?");
    assert_eq!(run.tick_past_settling(), Some(published(Some(claude()), State::Blocked)));
}

#[test]
fn a_skip_rule_freezes_the_state() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.until_published(Duration::from_secs(1)).unwrap();

    run.paint("transcript: ready> allow? busy");
    assert_eq!(run.until_published(Duration::from_secs(2)), None);
}

#[test]
fn an_idle_pane_whose_output_has_not_moved_is_not_read_again() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("ready>");
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Idle)));
    let reads = run.pane.screen_reads;
    for _ in 0..10 {
        run.tick();
    }
    assert_eq!(run.pane.screen_reads, reads, "an unchanged idle screen was read again");
    run.paint("busy");
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Working)));
    assert_eq!(run.pane.screen_reads, reads + 1);
}

#[test]
fn returning_to_the_shell_publishes_idle_and_then_unknown() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.until_published(Duration::from_secs(1)).unwrap();

    run.pane.group = Some(SHELL);
    assert_eq!(run.tick(), Some(process_state(Some(claude()), State::Idle)), "the agent finished");
    assert_eq!(run.tick(), Some(published(None, State::Unknown)), "and then it is gone");
    assert_eq!(run.detector.agent(), None);
}

/// With the clock an agent is judged by held still, its processes are still looked for, and its
/// grace does not run out.
#[test]
fn a_held_clock_stops_judgments_and_not_probes() {
    let mut run = Run::new();
    run.tick();
    run.pane.group = Some(AGENT_GROUP);
    run.paint("busy");
    let hold = |run: &mut Run, machine: Duration| {
        run.machine += machine;
        run.look().publication
    };
    assert_eq!(
        hold(&mut run, TICK_UNIDENTIFIED),
        Some(published(Some(claude()), State::Unknown)),
        "found with its clock held"
    );
    for _ in 0..20 {
        assert_eq!(hold(&mut run, STARTUP_GRACE), None, "the grace ran out on a held clock");
    }
    run.pass(STARTUP_GRACE);
    run.look();
    assert_eq!(run.look().publication, Some(published(Some(claude()), State::Working)));

    run.processes.agent = "mystery";
    let found = (0..6).map(|_| hold(&mut run, PROCESS_RECHECK_IDENTIFIED)).last().flatten();
    assert_eq!(found, Some(published(None, State::Unknown)), "never looked for again");
}

#[test]
fn an_agent_is_forgotten_only_after_six_probes_miss_it() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    // The agent's group is still in the foreground, but the probe cannot name it.
    run.processes.agent = "mystery";
    let mut probes = 0;
    while run.detector.agent().is_some() {
        run.pass(PROCESS_RECHECK_IDENTIFIED);
        run.tick();
        probes += 1;
        assert!(probes <= 6, "the agent outlived six misses");
    }
    assert_eq!(probes, 6);
}

#[test]
fn a_new_agent_does_not_inherit_the_last_title_or_progress() {
    let mut run = Run::new();
    run.tick();
    run.pane.set_title("⠂ left over");
    run.pane.progress = "4;1;50".to_string();
    run.start_agent();
    assert_eq!(run.pane.progress, "", "progress was cleared on the agent change");

    run.paint("nothing");
    let first = run.until_published(Duration::from_secs(1)).map(|(_, publication)| publication);
    assert_eq!(first, None, "the stale title counted");

    run.pane.set_title("⠄ fresh");
    run.paint("nothing still");
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Working)));
}

/// A dialog gone within [`DIALOG_SETTLE`] of first reading blocked is never published: whatever
/// waited for blocked would have sent its key to a screen that no longer holds the dialog.
#[test]
fn a_dialog_gone_before_it_settles_is_never_published() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("ready>");
    run.until_published(Duration::from_secs(1)).unwrap();

    run.paint("allow?");
    assert_eq!(run.tick(), None);
    run.paint("ready> again");
    let after = run.run_for(Duration::from_secs(2), None);
    assert!(after.iter().all(|publication| publication.state != State::Blocked), "{after:?}");
}

#[test]
fn reset_forgets_the_agent_and_finds_it_again() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("allow?");
    assert_eq!(run.tick_past_settling(), Some(published(Some(claude()), State::Blocked)));

    run.detector.reset();
    assert_eq!(run.detector.agent(), None);
    run.next = Duration::ZERO;
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Unknown)));
    run.settle();
    assert_eq!(run.tick_past_settling(), Some(published(Some(claude()), State::Blocked)));
}

#[test]
fn a_reset_publishes_the_truth_even_when_the_agent_went_with_its_manifest() {
    const SPRITE: &str = r#"
id = "sprite"
version = "2026.01.01.1"
min_engine_version = 1

[[rules]]
id = "busy"
state = "working"
priority = 10
contains = ["busy"]
"#;
    let mut run = Run::new();
    let (manifests, warnings) = Manifests::load(&crate::Sources {
        app: &[("sprite.toml".into(), SPRITE.into())],
        ..crate::Sources::default()
    });
    assert_eq!(warnings, []);
    run.manifests = manifests;
    run.processes.agent = "sprite";
    run.tick();
    run.pane.group = Some(AGENT_GROUP);
    run.tick();
    run.settle();
    run.paint("busy");
    let sprite = Agent::new("sprite");
    assert_eq!(run.tick(), Some(published(Some(sprite), State::Working)));

    // The only manifest that knew sprite is gone: nothing names it now.
    run.manifests = crate::manifests::shipped_in_checkout();
    run.detector.reset();
    run.next = Duration::ZERO;
    assert_eq!(run.tick(), Some(published(None, State::Unknown)));
    assert_eq!(run.until_published(Duration::from_secs(2)), None, "said once");
}

#[test]
fn a_title_written_again_after_an_agent_change_counts_though_it_is_the_same() {
    let mut run = Run::new();
    run.tick();
    run.pane.set_title("⠂ working on it");
    run.start_agent();
    run.paint("nothing");
    let first = run.until_published(Duration::from_secs(1)).map(|(_, publication)| publication);
    assert_eq!(first, None, "the old agent's title");

    // A restarted agent writing the title its predecessor left, word for word.
    run.pane.set_title("⠂ working on it");
    run.paint("nothing still");
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Working)));
}

/// A detector resumed from where another stood stands there too, its timers run on by however
/// long passed since.
#[test]
fn a_resumed_detector_goes_on_from_where_it_was_carried() {
    let carried = Carried {
        agent: Some(claude()),
        misses: 2,
        state: State::Working,
        visible: true,
        emitted: Some(published(Some(claude()), State::Working)),
        grace_left: Some(Duration::from_millis(1500)),
        idle_seen_ago: Some(Duration::from_millis(200)),
        idle_confirmations: 1,
        foreground_group: Some(4242),
        probed: true,
        shell_clear_pending: false,
        shell_exit_reported: false,
        title_pending: true,
        concluded: Some(published(Some(claude()), State::Idle)),
        report: Some(CarriedReport {
            agent: claude(),
            state: State::Working,
            ago: Duration::from_millis(500),
            confirmed: true,
        }),
        pending: Some(CarriedReport {
            agent: claude(),
            state: State::Blocked,
            ago: Duration::from_millis(300),
            confirmed: false,
        }),
        output_ago: Some(Duration::from_millis(50)),
        drift: Drift {
            rules_idle_ago: Some(Duration::from_secs(40)),
            unmatched_ago: None,
            working_ago: Some(Duration::from_secs(30)),
            active_ago: vec![Duration::from_secs(2), Duration::from_secs(1)],
        },
        blocker_ago: Some(Duration::from_secs(3)),
    };
    let now = a_moment();
    let detector = Detector::resumed(100, carried.clone(), now, Instant::now(), 7);
    assert_eq!(detector.agent(), Some(&claude()));
    assert_eq!(detector.title_writes_at_change, Some(7));

    let later = detector.carried(now + Duration::from_millis(100));
    assert_eq!(
        later,
        Carried {
            grace_left: Some(Duration::from_millis(1400)),
            idle_seen_ago: Some(Duration::from_millis(300)),
            report: Some(CarriedReport {
                ago: Duration::from_millis(600),
                ..carried.report.clone().expect("a report")
            }),
            pending: Some(CarriedReport {
                ago: Duration::from_millis(400),
                ..carried.pending.clone().expect("a pending report")
            }),
            output_ago: Some(Duration::from_millis(150)),
            drift: Drift {
                rules_idle_ago: Some(Duration::from_millis(40_100)),
                unmatched_ago: None,
                working_ago: Some(Duration::from_millis(30_100)),
                active_ago: vec![Duration::from_millis(2100), Duration::from_millis(1100)],
            },
            blocker_ago: Some(Duration::from_millis(3100)),
            ..carried
        }
    );
}

// ---- the agent's own reports ----

fn reported(state: State) -> Publication {
    Publication {
        agent: Some(claude()),
        state,
        source: StateSource::Hook,
        reported: true,
        unreadable: false,
        waiting: None,
        prompt_covered_by: None,
        answering: false,
    }
}

impl Run {
    fn report(&mut self, state: State) {
        self.detector.report(claude(), state, self.now);
    }

    /// Ticks for `span`, painting a new screen each tick when `moving`, and returns everything
    /// published.
    fn run_for(&mut self, span: Duration, moving: Option<&str>) -> Vec<Publication> {
        let start = self.now;
        let mut published = Vec::new();
        let mut frame = 0;
        while self.now - start < span {
            if let Some(screen) = moving {
                frame += 1;
                self.paint(&format!("{screen} {frame}"));
            }
            published.extend(self.tick());
        }
        published
    }

    fn unreadable_while_moving(&mut self, screen: &str) -> (Publication, UnreadableScreen) {
        let deadline = self.now + reporting::DRIFT + Duration::from_secs(2);
        let mut frame = 0;
        while self.now < deadline {
            frame += 1;
            self.paint(&format!("{screen} {frame}"));
            let tick = self.ticked();
            if let Some(unreadable) = tick.unreadable_screen {
                return (tick.publication.unwrap(), unreadable);
            }
        }
        panic!("the detector never said the moving screen was unreadable");
    }
}

#[test]
fn an_agents_own_report_outranks_the_rules() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("ready>");
    run.until_published(Duration::from_secs(2));

    run.report(State::Working);
    assert_eq!(run.tick(), Some(reported(State::Working)));
    run.report(State::Blocked);
    assert_eq!(run.run_for(reporting::STILL + DIALOG_SETTLE, None), [reported(State::Blocked)]);
    run.report(State::Idle);
    assert_eq!(run.tick(), Some(reported(State::Idle)));
}

#[test]
fn a_report_during_the_grace_is_published_at_once() {
    let mut run = Run::new();
    run.tick();
    run.pane.group = Some(AGENT_GROUP);
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Unknown)));
    run.report(State::Working);
    assert_eq!(run.tick(), Some(reported(State::Working)));
}

#[test]
fn a_working_report_goes_stale_once_the_screen_stops_moving() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("ready>");
    run.until_published(Duration::from_secs(2));
    run.report(State::Working);
    run.tick();

    assert_eq!(run.run_for(Duration::from_secs(20), Some("thinking")), []);
    let quiet = run.run_for(reporting::QUIET + Duration::from_secs(1), None);
    assert_eq!(quiet.last(), Some(&process_state(Some(claude()), State::Idle)), "{quiet:?}");
}

#[test]
fn a_blocked_or_idle_report_holds_however_still_the_screen() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.until_published(Duration::from_secs(2));
    for state in [State::Blocked, State::Idle] {
        run.report(state);
        let published = run.until_published(reporting::STILL + Duration::from_secs(1));
        assert_eq!(published.map(|(_, publication)| publication), Some(reported(state)));
        assert_eq!(run.run_for(Duration::from_secs(30), None), []);
    }
}

/// A hook can say blocked while the turn's spinner goes on: Claude Code and Codex fire
/// `PermissionRequest` before their prompt draws, and for an approval nobody is asked for. The
/// report the turn made before stands, and the blocked one never counts while the screen moves.
#[test]
fn a_blocked_report_the_screen_has_not_shown_waits_while_the_screen_moves() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.until_published(Duration::from_secs(2));
    run.report(State::Working);
    assert_eq!(run.tick(), Some(reported(State::Working)));

    run.report(State::Blocked);
    let running = run.run_for(Duration::from_secs(10), Some("busy"));
    assert_eq!(running, [], "the pane read otherwise while its turn went on");
    let still = run.run_for(Duration::from_secs(5), None);
    assert!(
        still.iter().all(|publication| publication.state != State::Blocked),
        "a report output had run past counted once the screen stopped: {still:?}"
    );
}

/// A prompt the rules cannot read sits still: the blocked report counts once the screen has
/// for [`reporting::STILL`], and not before.
#[test]
fn a_blocked_report_counts_once_the_screen_sits_still() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.until_published(Duration::from_secs(2));
    run.report(State::Working);
    run.tick();

    run.report(State::Blocked);
    run.run_for(Duration::from_millis(600), Some("busy"));
    let (after, publication) =
        run.until_published(Duration::from_secs(3)).expect("the report counted");
    assert_eq!(publication, reported(State::Blocked));
    assert!(after >= reporting::STILL, "counted after {after:?} of a still screen");
}

/// A blocked report still waiting when the pane is handed over goes on waiting in the detector
/// that takes it, and counts once the screen sits still there: its hook does not run again.
#[test]
fn a_blocked_report_waiting_for_the_screen_is_handed_over_with_it() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.until_published(Duration::from_secs(2));
    run.report(State::Working);
    run.tick();
    run.report(State::Blocked);
    run.run_for(Duration::from_millis(300), Some("busy"));

    let carried = run.detector.carried(run.now);
    run.detector = Detector::resumed(SHELL, carried, run.now, run.machine, 0);
    let (_, publication) =
        run.until_published(Duration::from_secs(3)).expect("the report counted after the handoff");
    assert_eq!(publication, reported(State::Blocked));
}

/// A blocked report the rules read too counts at once, however much else moves.
#[test]
fn a_blocked_report_the_rules_read_counts_at_once() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.run_for(Duration::from_secs(2), Some("busy"));
    run.paint("allow? busy");
    run.tick();
    run.report(State::Blocked);
    assert_eq!(run.tick(), Some(reported(State::Blocked)));
}

/// A permission prompt approved: nothing reports until the tool finishes, and the tool can run
/// for minutes with the screen moving. A report of waiting on you stops counting then, and the
/// rules read what the screen shows.
#[test]
fn a_blocked_report_yields_to_a_screen_that_keeps_moving() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("allow?");
    run.until_published(Duration::from_secs(2));
    run.report(State::Blocked);
    assert_eq!(run.tick(), Some(reported(State::Blocked)));

    let running = run.run_for(Duration::from_mins(4), Some("busy"));
    let last = running.last().expect("something was published");
    assert_eq!((last.state, last.reported), (State::Working, false), "{running:?}");
    assert!(
        running
            .iter()
            .all(|publication| !publication.reported || publication.state != State::Blocked),
        "{running:?}"
    );
}

/// Esc at a permission prompt, or a denial, runs no hook: the prompt goes, Claude Code is back
/// at its own, and the screen is still from then on. A blocked report the rules confirmed gives
/// way once they read something else.
#[test]
fn a_blocked_report_gives_way_once_the_prompt_it_described_is_gone() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.until_published(Duration::from_secs(2));
    run.report(State::Blocked);
    run.paint("allow?");
    assert_eq!(run.tick_past_settling(), Some(reported(State::Blocked)));

    run.paint("ready>");
    let after = run.run_for(Duration::from_secs(5), None);
    let last = after.last().expect("something was published");
    assert_eq!((last.state, last.reported), (State::Idle, false), "{after:?}");
}

/// A dialog opened at an idle agent, as Codex's `/new` opens its question, runs no hook: the
/// idle report the rules confirmed gives way to the dialog they read.
#[test]
fn an_idle_report_gives_way_to_a_dialog_drawn_after_it() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("ready>");
    run.until_published(Duration::from_secs(2));
    run.report(State::Idle);
    run.run_for(Duration::from_secs(1), None);

    run.paint("allow?");
    let after = run.run_for(Duration::from_secs(5), None);
    let last = after.last().expect("something was published");
    assert_eq!((last.state, last.reported), (State::Blocked, false), "{after:?}");
}

/// Esc at a prompt, and the pane handed to another daemon before the report has given way: the
/// daemon it goes to knows the rules read the prompt, and lets the report go as this one would.
#[test]
fn a_blocked_report_gives_way_after_a_handoff_as_it_would_have_before() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.until_published(Duration::from_secs(2));
    run.report(State::Blocked);
    run.paint("allow?");
    assert_eq!(run.tick_past_settling(), Some(reported(State::Blocked)));
    run.paint("ready>");
    run.run_for(Duration::from_secs(1), None);

    run.detector = Detector::resumed(SHELL, run.detector.carried(run.now), run.now, run.machine, 0);
    let after = run.run_for(Duration::from_secs(5), None);
    let last = after.last().expect("something was published");
    assert_eq!((last.state, last.reported), (State::Idle, false), "{after:?}");
}

/// A sibling's working report that lands just after the prompt draws: the prompt was already on
/// screen when it came, so the pane never reads working in between.
#[test]
fn a_working_report_just_after_a_prompt_draws_leaves_the_pane_blocked() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.run_for(Duration::from_secs(2), Some("busy"));
    run.report(State::Blocked);
    let mut seen = run.run_for(Duration::from_millis(500), Some("allow? busy"));
    run.report(State::Working);
    seen.extend(run.run_for(Duration::from_secs(5), Some("allow? busy")));
    assert!(seen.iter().all(|publication| publication.state == State::Blocked), "{seen:?}");
}

/// The same across a handoff: the daemon a pane goes to knows how long the prompt has been up.
#[test]
fn a_prompt_outranks_a_working_report_straight_through_a_handoff() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.run_for(Duration::from_secs(2), Some("busy"));
    run.report(State::Blocked);
    run.run_for(Duration::from_secs(3), Some("allow? busy"));
    run.report(State::Working);
    let mut seen = run.run_for(Duration::from_secs(1), Some("allow? busy"));

    run.detector = Detector::resumed(SHELL, run.detector.carried(run.now), run.now, run.machine, 0);
    seen.extend(run.run_for(Duration::from_secs(5), Some("allow? busy")));
    assert!(seen.iter().all(|publication| publication.state == State::Blocked), "{seen:?}");
}

/// A prompt the rules read as blocked, with something else animating beside it: the report and
/// the rules agree, and the screen moving is no reason to stop counting it.
#[test]
fn a_blocked_report_the_rules_agree_with_holds_while_the_screen_moves() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.until_published(Duration::from_secs(2));
    run.report(State::Blocked);
    run.paint("allow?");
    assert_eq!(run.tick_past_settling(), Some(reported(State::Blocked)));

    let waiting = run.run_for(Duration::from_mins(4), Some("allow? busy"));
    assert_eq!(waiting, [], "the report stopped counting");
}

/// A hook can run before its prompt is drawn, while the rules still read the turn's spinner.
/// The prompt drawn a moment later confirms the report rather than the spinner ending it.
#[test]
fn a_blocked_report_that_comes_before_its_prompt_is_drawn_holds() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.run_for(Duration::from_secs(2), Some("busy"));
    run.report(State::Blocked);
    run.run_for(Duration::from_millis(300), Some("busy"));
    run.paint("allow?");
    let waiting = run.run_for(Duration::from_secs(30), None);
    assert!(waiting.iter().all(|publication| publication.reported), "{waiting:?}");
    assert_eq!(run.detector.effective(run.now, &run.manifests), Some(reported(State::Blocked)));
}

/// Two sub-agents at once: one asks permission, and the other goes on calling tools, each of
/// which reports working when it ends, while their timer keeps the screen moving. The prompt
/// is still waiting on you, and the pane says so; once it closes, the working report counts
/// again.
#[test]
fn a_prompt_on_screen_outranks_a_working_report_from_beside_it() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.run_for(Duration::from_secs(2), Some("busy"));
    run.report(State::Blocked);
    run.run_for(Duration::from_secs(3), Some("allow? busy"));
    assert_eq!(run.detector.effective(run.now, &run.manifests), Some(reported(State::Blocked)));

    let mut seen = Vec::new();
    for _ in 0..60 {
        run.report(State::Working);
        seen.extend(run.run_for(Duration::from_secs(1), Some("allow? busy")));
        assert_eq!(
            run.detector.effective(run.now, &run.manifests).map(|publication| publication.state),
            Some(State::Blocked),
            "{seen:?}"
        );
    }
    assert!(seen.iter().all(|publication| publication.state == State::Blocked), "{seen:?}");

    let approved = run.run_for(Duration::from_secs(3), Some("busy"));
    assert_eq!(approved.last(), Some(&reported(State::Working)), "{approved:?}");
}

/// A report the rules never read the same way stops counting after output in each of three
/// seconds running, and output every 1.8 s, which leaves some seconds out, is not that.
#[test]
fn an_unconfirmed_report_lapses_on_output_in_every_second_and_not_less() {
    let lapses = |every: Duration| {
        let mut run = Run::new();
        run.tick();
        run.start_agent();
        run.paint("nothing a rule knows");
        run.until_published(Duration::from_secs(2));
        run.report(State::Blocked);
        let counted = run.until_published(reporting::STILL + Duration::from_secs(1));
        assert_eq!(counted.map(|(_, publication)| publication), Some(reported(State::Blocked)));
        let start = run.now;
        let mut painted = start;
        let mut frame = 0;
        let mut published = Vec::new();
        while run.now - start < Duration::from_secs(8) {
            if run.now - painted >= every {
                painted = run.now;
                frame += 1;
                run.paint(&format!("still nothing {frame}"));
            }
            published.extend(run.tick());
        }
        published.iter().any(|publication| !publication.reported)
    };
    assert!(lapses(Duration::from_millis(1200)), "output every 1.2 s is output every second");
    assert!(!lapses(Duration::from_millis(1800)), "output every 1.8 s leaves seconds out");
}

/// An idle report while a background task keeps the screen moving is the rules' to read.
#[test]
fn an_idle_report_yields_to_a_screen_that_keeps_moving() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("ready>");
    run.until_published(Duration::from_secs(2));
    run.report(State::Idle);
    assert_eq!(run.tick(), Some(reported(State::Idle)));

    let running = run.run_for(Duration::from_secs(10), Some("busy"));
    let last = running.last().expect("something was published");
    assert_eq!((last.state, last.reported), (State::Working, false), "{running:?}");
}

#[test]
fn codex_ignores_brief_unprompted_working_signals_at_idle() {
    for hooked in [false, true] {
        for title_only in [false, true] {
            let mut run = Run::new();
            run.manifests = crate::manifests::shipped_in_checkout();
            run.processes.agent = "codex";
            run.tick();
            run.pane.group = Some(AGENT_GROUP);
            run.tick();
            run.settle();
            let codex = Agent::new("codex");
            run.paint("›\n\n  example");
            assert_eq!(run.until_published(Duration::from_secs(1)).unwrap().1.state, State::Idle);
            if hooked {
                run.detector.report(codex.clone(), State::Idle, run.now);
                assert!(run.tick().unwrap().reported);
            }
            run.pass(Duration::from_hours(16));

            let paint_busy = |run: &mut Run| {
                if title_only {
                    run.pane.set_title("⠹ example");
                    run.paint("›\n\n  footer updated");
                } else {
                    run.paint("◦ Working (0s • esc to interrupt)\n›\n\n  example");
                }
            };
            paint_busy(&mut run);
            let blip = run.run_for(Duration::from_millis(1505), None);
            run.pane.set_title("example");
            run.paint("›\n\n  example");
            let after = run.run_for(Duration::from_secs(2), None);
            assert!(
                blip.is_empty() && after.is_empty(),
                "hooked={hooked} title_only={title_only} {blip:?} {after:?}"
            );

            run.pane.input_at = Some(run.now);
            paint_busy(&mut run);
            assert_eq!(run.tick().unwrap().state, State::Working);
            run.pass(Duration::from_secs(1));
            run.pane.input_at = Some(run.now);
            if hooked {
                run.detector.report(codex, State::Idle, run.now);
                assert_eq!(run.tick(), None, "Codex is still finishing its Stop hooks");
            }
            run.pane.set_title("example");
            run.paint("›\n\n  example");
            let (wait, idle) = run.until_published(Duration::from_secs(1)).unwrap();
            assert_eq!(idle.state, State::Idle);
            assert!(wait < Duration::from_secs(1), "the real turn ended after {wait:?}");

            paint_busy(&mut run);
            assert_eq!(
                run.tick().unwrap().state,
                State::Working,
                "a follow-up queued during the previous turn starts at once"
            );
        }
    }
}

#[test]
fn codex_keeps_an_idle_report_until_its_working_spinner_ends() {
    for resume in [false, true] {
        let mut run = Run::new();
        run.manifests = crate::manifests::shipped_in_checkout();
        run.processes.agent = "codex";
        run.tick();
        run.pane.group = Some(AGENT_GROUP);
        run.tick();
        run.settle();
        run.pane.set_title("⠹ worker");
        run.paint("◦ Working (0s • esc to interrupt) · Running hook\n›");
        run.run_for(Duration::from_secs(2), None);
        run.detector.report(Agent::new("codex"), State::Idle, run.now);
        let next = run.tick();
        assert!(
            next.as_ref().is_none_or(|publication| publication.state == State::Working),
            "idle was published while Codex was still finishing its hook: {next:?}"
        );
        let quiet = run.run_for(reporting::QUIET + Duration::from_secs(1), None);
        assert!(quiet.iter().all(|publication| publication.state == State::Working));
        run.pane.set_title("worker");
        for seconds in 0..15 {
            let screen = format!("◦ Working ({seconds}s • esc to interrupt) · Running hook\n›");
            run.paint(&screen);
            let ticking = run.run_for(Duration::from_secs(1), None);
            assert!(ticking.iter().all(|publication| publication.state == State::Working));
        }
        assert_eq!(run.detector.carried(run.now).report.unwrap().state, State::Idle);
        if resume {
            let carried = run.detector.carried(run.now);
            run.detector =
                Detector::resumed(SHELL, carried, run.now, run.machine, run.pane.title_writes);
            run.pane.set_title("⠸ worker");
            assert!(run.tick().is_none_or(|publication| publication.state == State::Working));
        }
        run.pane.set_title("worker");
        run.paint("›\n\n  04:00:00 · last call 1m ago");
        let idle = run.until_published(Duration::from_secs(2)).unwrap().1;
        assert_eq!(idle.state, State::Idle);
        assert!(idle.reported, "the stored report was lost while its spinner ran");
    }
}

#[test]
fn codex_abort_ends_working_even_while_the_status_line_keeps_redrawing() {
    let mut run = Run::new();
    run.manifests = crate::manifests::shipped_in_checkout();
    run.processes.agent = "codex";
    run.tick();
    run.pane.group = Some(AGENT_GROUP);
    run.tick();
    run.settle();
    let codex = Agent::new("codex");

    run.pane.set_title("⠹ worker");
    run.paint("◦ Working (3s • esc to interrupt)\n›");
    run.detector.report(codex.clone(), State::Working, run.now);
    run.run_for(Duration::from_secs(2), None);

    let abort = concat!(
        "ⓘ This content can’t be shown\n",
        "  We take extra care with some cybersecurity requests.\n",
        "  Learn more: https://help.openai.com/en/articles/20001326\n\n",
        "› Ask Codex to do anything\n────────────────────────────────────────",
    );
    run.pane.set_title("worker");
    let redraw = |seconds: u64| format!("{abort}\n  13:00:{seconds:02} · last call 769m ago");
    for seconds in 0..15 {
        run.run_for(Duration::from_secs(1), Some(&redraw(seconds)));
    }
    let state = |run: &mut Run| run.detector.effective(run.now, &run.manifests).unwrap();
    let ended = state(&mut run);
    assert_eq!((ended.state, ended.reported), (State::Idle, false));

    run.detector.report(codex, State::Working, run.now);
    for seconds in 15..20 {
        run.run_for(Duration::from_secs(1), Some(&redraw(seconds)));
    }
    let next = state(&mut run);
    assert_eq!((next.state, next.reported), (State::Working, true));

    run.pane.set_title("⠹ worker");
    run.run_for(Duration::from_secs(1), Some("◦ Working (0s • esc to interrupt)\n›"));
    run.pane.set_title("worker");
    let after_new_request = abort.replace("› Ask", "› Try another task\n\n› Ask");
    run.run_for(Duration::from_secs(2), Some(&after_new_request));
    let next = state(&mut run);
    assert_eq!((next.state, next.reported), (State::Working, true));
}

#[test]
fn codexs_idle_report_gives_way_to_its_rate_limit_dialog() {
    let mut run = Run::new();
    run.manifests = crate::manifests::shipped_in_checkout();
    run.processes.agent = "codex";
    run.pane.group = Some(AGENT_GROUP);
    run.tick();
    run.settle();
    run.paint("Working (0s)\n› ");
    let working = run.until_published(Duration::from_secs(1)).unwrap().1;
    assert_eq!(working.state, State::Working);
    run.detector.report(Agent::new("codex"), State::Idle, run.now);

    let fixture =
        include_str!("../../../../corpus/codex-0.167.2/rate-limit-selector-reconstructed.txt");
    let (_, selector) = fixture.split_once("\n\n").unwrap();
    let agent = Agent::new("codex");
    let input = Input { screen: selector, ..Input::default() };
    assert_eq!(run.manifests.detect(Some(&agent), input).state, State::Blocked);
    assert_eq!(run.manifests.prompt(&agent, input, selector), None);
    run.paint(selector);
    let states = run.run_for(Duration::from_secs(8), None);
    let last = states.last().expect("the screen changed what the pane shows");
    assert_eq!((last.state, last.reported), (State::Blocked, false), "{states:?}");
}

#[test]
fn an_idle_report_still_outranks_a_spinner_without_the_manifest_opt_in() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.pane.set_title("⠹ worker");
    run.paint("busy");
    run.run_for(Duration::from_secs(2), None);
    run.report(State::Idle);
    assert_eq!(run.tick(), Some(reported(State::Idle)));
}

#[test]
fn opting_in_does_not_defer_idle_behind_an_inferred_working_screen() {
    let manifest = MANIFEST.replace(
        "min_engine_version = 1",
        "min_engine_version = 19\ndefer_idle_while_working = true",
    );
    let mut run = Run::with_manifest(&manifest);
    run.tick();
    run.start_agent();
    run.paint("busy");
    run.run_for(Duration::from_secs(2), None);
    run.report(State::Idle);
    assert_eq!(run.tick(), Some(reported(State::Idle)));
}

/// A detector resumed from one that recorded no conclusion of the rules, as a daemon from before
/// they were recorded hands over, still lays a report over what was last published rather than
/// holding every report back until the rules see a change.
#[test]
fn a_resumed_report_counts_without_a_recorded_conclusion() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    let mut carried = run.detector.carried(run.now);
    carried.concluded = None;
    carried.report = Some(CarriedReport {
        agent: claude(),
        state: State::Blocked,
        ago: Duration::ZERO,
        confirmed: false,
    });
    run.detector = Detector::resumed(SHELL, carried, run.now, run.machine, 0);
    // What the next tick lays the report over, before the rules conclude anything.
    let effective =
        run.detector.effective(run.now, &run.manifests).expect("a report with nothing concluded");
    assert_eq!(effective, reported(State::Blocked));
    assert_eq!(run.tick_past_settling(), Some(reported(State::Blocked)));
}

#[test]
fn a_report_stops_counting_when_the_agent_leaves() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.report(State::Working);
    assert_eq!(run.tick(), Some(reported(State::Working)));

    run.pane.group = Some(SHELL);
    let left = run.run_for(Duration::from_secs(3), None);
    assert!(left.iter().all(|publication| !publication.reported), "{left:?}");
    run.pane.group = Some(AGENT_GROUP);
    let back = run.run_for(Duration::from_secs(5), None);
    assert!(back.iter().all(|publication| !publication.reported), "{back:?}");
}

#[test]
fn a_report_before_the_agent_is_found_waits_briefly_for_it() {
    let mut run = Run::new();
    run.tick();
    run.report(State::Working);
    run.tick();
    run.pane.group = Some(AGENT_GROUP);
    let found = run.run_for(Duration::from_millis(900), None);
    assert!(found.contains(&reported(State::Working)), "{found:?}");

    let mut run = Run::new();
    run.tick();
    run.report(State::Working);
    run.run_for(reporting::UNCONFIRMED + Duration::from_millis(500), None);
    run.pane.group = Some(AGENT_GROUP);
    let late = run.run_for(Duration::from_secs(1), None);
    assert!(late.iter().all(|publication| !publication.reported), "{late:?}");
}

#[test]
fn a_moving_screen_no_rule_reads_is_said_to_be_unreadable() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    let (published, warning) = run.unreadable_while_moving("spinning");
    assert!(published.unreadable);
    assert_eq!(warning.reason, UnreadableReason::Unmatched);
    assert_eq!(warning.last_matched_rule, None);
    assert_eq!(warning.report, None);
    run.paint("still spinning");
    assert_eq!(run.ticked().unreadable_screen, None);

    let read = run.run_for(Duration::from_secs(1), Some("ready>"));
    assert!(read.last().is_some_and(|last| !last.unreadable), "a rule reads it again: {read:?}");
}

#[test]
fn rules_reading_idle_while_the_agent_reports_working_are_unreadable() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.report(State::Working);
    run.run_for(Duration::from_secs(30), Some("ready>"));
    run.report(State::Working);
    let reported_at = run.now;
    let (published, warning) = run.unreadable_while_moving("ready>");
    assert_eq!(published.state, State::Working);
    assert!(published.reported && published.unreadable);
    assert_eq!(warning.reason, UnreadableReason::IdleAgainstWorking);
    assert_eq!(warning.last_matched_rule.as_deref(), Some("prompt"));
    assert_eq!(warning.report, Some((State::Working, run.now - reported_at)));
}

#[test]
fn an_unmatched_screen_keeps_its_last_match_and_working_report_in_the_warning() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.run_for(Duration::from_secs(1), Some("busy"));
    run.report(State::Working);
    let reported_at = run.now;
    let (published, warning) = run.unreadable_while_moving("spinning");
    assert_eq!(published.state, State::Working);
    assert!(published.reported && published.unreadable);
    assert_eq!(warning.reason, UnreadableReason::Unmatched);
    assert_eq!(warning.last_matched_rule.as_deref(), Some("busy"));
    assert_eq!(warning.report, Some((State::Working, run.now - reported_at)));
}

/// A manifest that says nothing of idle, as 11 of the built-in ones do.
const NO_IDLE_RULE: &str = r#"
id = "claude"
version = "9999.1"
min_engine_version = 1

[[rules]]
id = "busy"
state = "working"
priority = 10
contains = ["busy"]
"#;

#[test]
fn a_manifest_with_no_idle_rule_keeps_its_startup_fallback() {
    let mut run = Run::with_manifest(NO_IDLE_RULE);
    run.tick();
    run.paint("an ordinary prompt");
    run.start_agent();
    assert_eq!(run.tick(), Some(process_state(Some(claude()), State::Idle)));
}

/// A harness whose manifest leaves idle to the fallback, reworded so no rule reads it while it
/// works: its screen keeps moving and nothing matches, which is what drift exists to say.
#[test]
fn a_moving_screen_is_unreadable_for_a_manifest_with_no_idle_rule() {
    let mut run = Run::with_manifest(NO_IDLE_RULE);
    run.tick();
    run.start_agent();
    let published = run.run_for(reporting::DRIFT + Duration::from_secs(2), Some("⣾ reworded"));
    assert!(published.last().is_some_and(|last| last.unreadable), "{published:?}");
}

/// Many harnesses' manifests say nothing of idle and leave it to the fallback, so a screen no
/// rule matches is how they read idle. Typing a long prompt into one keeps its screen moving,
/// and that is not the rules failing to read it.
#[test]
fn typing_into_an_agent_whose_manifest_has_no_idle_rule_is_not_unreadable() {
    let mut run = Run::with_manifest(NO_IDLE_RULE);
    run.tick();
    run.start_agent();
    let start = run.now;
    let mut typed = Vec::new();
    let mut prompt = String::from("> ");
    while run.now - start < reporting::DRIFT + Duration::from_secs(2) {
        prompt.push('a');
        run.pane.input_at = Some(run.now);
        run.paint(&prompt);
        typed.extend(run.tick());
    }
    assert!(typed.iter().all(|publication| !publication.unreadable), "{typed:?}");
}

/// A pane whose screen the rules cannot read is still unreadable on the daemon it is handed to,
/// from its first tick: learning it again there would clear it for a minute, and say it again.
#[test]
fn unreadable_stays_so_across_a_handoff() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    let published = run.run_for(reporting::DRIFT + Duration::from_secs(2), Some("spinning"));
    assert!(published.last().is_some_and(|last| last.unreadable), "{published:?}");

    let carried = run.detector.carried(run.now);
    run.detector = Detector::resumed(SHELL, carried, run.now, run.machine, 0);
    let after = run.run_for(Duration::from_secs(5), Some("still spinning"));
    assert!(after.iter().all(|publication| publication.unreadable), "{after:?}");
}

#[test]
fn a_still_screen_is_never_unreadable() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("nothing a rule knows");
    let published = run.run_for(reporting::DRIFT * 2, None);
    assert!(published.iter().all(|publication| !publication.unreadable), "{published:?}");
}

/// Under load a job's exec can land late in the window its group change opened: after the last
/// probe the window makes, with the agent's first paint still inside it. That paint cannot open a
/// window of its own while this one is open, and once it closes nothing probes a pane whose group
/// holds still - so the agent is never found.
#[test]
fn an_agent_that_starts_after_the_windows_last_probe_is_still_found() {
    let mut run = Run::new();
    run.tick();
    // The shell has forked the job into a group of its own and not yet exec'd it.
    run.processes.agent = "zsh";
    run.pane.group = Some(AGENT_GROUP);
    run.tick();
    let window_opened = run.now;
    while run.now - window_opened < Duration::from_millis(7500) {
        assert_eq!(run.tick(), None);
    }

    run.processes.agent = "claude";
    run.paint("ready>");

    let found = run.until_published(Duration::from_secs(30));
    assert_eq!(found.map(|(_, publication)| publication.agent), Some(Some(claude())));
}

/// The markers' manifest with an idle rule that says what the agent waits on.
const WAITING_RULE: &str = r#"
id = "claude"
version = "9999.1"
min_engine_version = 16

[[rules]]
id = "busy"
state = "working"
priority = 10
contains = ["busy"]

[[rules]]
id = "prompt"
state = "idle"
priority = 10
visible_idle = true
contains = ["ready>"]

[[rules]]
id = "shells"
state = "idle"
waiting = "its background shells"
contains = ["still running"]
"#;

/// An agent at its prompt is published waiting on what its rule says, and published again once
/// the wait comes or goes with the state still idle: the prompt box can be drawn a frame before
/// the line saying what still runs. At work, nothing is waited on.
#[test]
fn a_wait_the_screen_shows_is_published_with_idle_and_whenever_it_changes() {
    let mut run = Run::with_manifest(WAITING_RULE);
    run.tick();
    run.start_agent();
    let waiting = |state: State, on: Option<&str>| Publication {
        waiting: on.map(str::to_string),
        ..published(Some(claude()), state)
    };

    run.paint("ready>");
    assert_eq!(run.until_published(Duration::from_secs(1)).unwrap().1, waiting(State::Idle, None));
    run.paint("done · 1 shell still running\nready>");
    let on_shells = waiting(State::Idle, Some("its background shells"));
    assert_eq!(run.until_published(Duration::from_secs(1)).unwrap().1, on_shells);
    run.paint("busy");
    assert_eq!(
        run.until_published(Duration::from_secs(1)).unwrap().1,
        waiting(State::Working, None)
    );
    run.paint("done · 1 shell still running\nready>");
    assert_eq!(run.until_published(Duration::from_secs(1)).unwrap().1, on_shells);
    run.paint("ready>");
    assert_eq!(run.until_published(Duration::from_secs(1)).unwrap().1, waiting(State::Idle, None));
}

/// A wait the screen goes on showing is published for the limit and no longer, even with the
/// screen unchanged; the agent then reads plain idle until the screen stops showing it, and a
/// new turn's wait has the whole limit again.
#[test]
fn a_wait_the_screen_shows_too_long_is_no_longer_published() {
    let mut run = Run::with_manifest(WAITING_RULE);
    run.detector.limit_waits(Duration::from_secs(5));
    run.tick();
    run.start_agent();
    let waits = |run: &mut Run| run.until_published(Duration::from_secs(1)).unwrap().1.waiting;

    run.paint("done · 1 shell still running\nready>");
    assert_eq!(waits(&mut run).as_deref(), Some("its background shells"));
    let (after, expired) = run.until_published(Duration::from_secs(10)).expect("expired");
    assert_eq!((expired.state, expired.waiting), (State::Idle, None));
    assert!(after >= Duration::from_secs(4), "published waiting for only {after:?}");
    run.paint("done · 1 shell still running\nready> a draft");
    assert_eq!(run.until_published(Duration::from_secs(10)), None, "the same wait, waited out");

    run.paint("busy");
    assert_eq!(run.until_published(Duration::from_secs(1)).unwrap().1.state, State::Working);
    run.paint("done · 1 shell still running\nready>");
    assert_eq!(waits(&mut run).as_deref(), Some("its background shells"));
    let (after, _) = run.until_published(Duration::from_secs(10)).expect("expired again");
    assert!(after >= Duration::from_secs(4), "published waiting for only {after:?}");
}

/// A report of work outranks the screen, and what the screen says is waited on with it.
#[test]
fn an_agent_reported_at_work_waits_on_nothing() {
    let mut run = Run::with_manifest(WAITING_RULE);
    run.tick();
    run.start_agent();
    run.paint("done · 1 shell still running\nready>");
    assert!(run.until_published(Duration::from_secs(1)).unwrap().1.waiting.is_some());
    run.report(State::Working);
    let publication = run.until_published(Duration::from_secs(1)).unwrap().1;
    assert_eq!((publication.state, publication.waiting), (State::Working, None));
}

// ---- a dialog answered ----

impl Run {
    /// Claude at a dialog the rules read, published blocked.
    fn at_a_dialog() -> Run {
        let mut run = Run::new();
        run.tick();
        run.start_agent();
        run.paint("allow?");
        let (_, publication) = run.until_published(Duration::from_secs(1)).unwrap();
        assert_eq!(publication.state, State::Blocked);
        run
    }

    /// A Return or Esc typed at the dialog, and the tick it brings at once.
    fn answer(&mut self) -> Option<Publication> {
        self.detector.answered(self.now);
        self.tick()
    }
}

/// Answered, the pane reads working at once, saying it is only the key. A screen that still
/// shows the dialog says nothing yet about what came of the key - the harness may not have
/// redrawn - however often the pane produces output that leaves its text as it was.
#[test]
fn a_dialog_answered_reads_working_until_its_screen_changes() {
    let mut run = Run::at_a_dialog();
    let answering = Publication { answering: true, ..published(Some(claude()), State::Working) };
    assert_eq!(run.answer(), Some(answering));
    for _ in 0..5 {
        run.pane.content_seq += 1;
        assert_eq!(run.tick(), None);
    }
}

#[test]
fn a_dialog_answered_reads_what_its_new_screen_shows() {
    let mut run = Run::at_a_dialog();
    run.answer();
    run.paint("ready>");
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Idle)));
}

/// A frame part way through the redraw can still hold the dialog's words, so a dialog read on a
/// changed screen counts once the screen has sat still for a read: a second dialog, drawn after
/// the first, does.
#[test]
fn a_dialog_read_on_a_changed_screen_counts_once_it_sits_still() {
    let mut run = Run::at_a_dialog();
    run.answer();
    run.paint("allow? half drawn");
    assert_eq!(run.tick(), None);
    run.paint("ready>");
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Idle)));

    run.paint("allow?");
    run.until_published(Duration::from_secs(1)).unwrap();
    run.answer();
    run.paint("allow? the next question");
    assert_eq!(run.tick(), None);
    assert_eq!(run.tick_past_settling(), Some(published(Some(claude()), State::Blocked)));
}

/// A key that changed nothing - a Return the harness never took - reads blocked again once the
/// window runs out.
#[test]
fn a_dialog_whose_screen_never_changes_reads_blocked_again_after_a_while() {
    let mut run = Run::at_a_dialog();
    let key = run.now;
    run.answer();
    let (_, publication) = run.until_published(ANSWERED_CAP * 2).expect("blocked again");
    assert_eq!(publication, published(Some(claude()), State::Blocked));
    let after = run.now - key;
    assert!(after >= ANSWERED_CAP, "blocked again {after:?} after the key");
}

impl Run {
    /// Ticks for `span` and returns every key the detector said a dialog ignored.
    fn keys_ignored_within(&mut self, span: Duration) -> Vec<KeyIgnored> {
        let start = self.now;
        let mut ignored = Vec::new();
        while self.now - start < span {
            ignored.extend(self.ticked().key_ignored);
        }
        ignored
    }
}

/// The same key is reported once, with how long the pane had been published blocked when it
/// came, so a log can tell a key sent the moment a wait answered from one sent long after.
#[test]
fn a_key_a_dialog_never_took_is_reported_once() {
    let mut run = Run::at_a_dialog();
    run.run_for(Duration::from_secs(2), None);
    run.answer();
    let ignored = run.keys_ignored_within(ANSWERED_CAP * 3);
    assert_eq!(ignored.len(), 1, "{ignored:?}");
    assert!(ignored[0].blocked_for.is_some_and(|blocked| blocked >= Duration::from_secs(2)));
}

/// A pane handed over already blocked never became blocked under this detector, so how long it
/// had been is not known, rather than nothing.
#[test]
fn a_key_ignored_after_a_handoff_does_not_claim_a_duration() {
    let mut run = Run::at_a_dialog();
    run.detector = Detector::resumed(SHELL, run.detector.carried(run.now), run.now, run.machine, 0);
    run.run_for(Duration::from_secs(2), None);
    run.answer();
    let ignored = run.keys_ignored_within(ANSWERED_CAP * 3);
    assert_eq!(ignored, [KeyIgnored { blocked_for: None }]);
}

#[test]
fn a_key_that_closed_its_dialog_is_not_reported() {
    let mut run = Run::at_a_dialog();
    run.answer();
    run.paint("ready>");
    assert_eq!(run.keys_ignored_within(ANSWERED_CAP * 2), []);
}

/// A blocked report from before the key gives way as soon as the screen shows the dialog gone,
/// rather than holding the pane blocked while the rules read otherwise.
#[test]
fn a_blocked_report_from_before_the_key_gives_way_to_the_new_screen() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.report(State::Blocked);
    run.paint("allow?");
    assert_eq!(run.until_published(Duration::from_secs(1)).unwrap().1, reported(State::Blocked));

    run.answer();
    run.paint("busy");
    assert_eq!(
        run.tick(),
        Some(published(Some(claude()), State::Working)),
        "working, as it already reads, and no longer only for the key"
    );
    run.paint("ready>");
    assert_eq!(run.tick(), Some(published(Some(claude()), State::Idle)));
}

/// What the agent says after the key outranks the guess.
#[test]
fn a_report_after_the_key_ends_the_window() {
    let mut run = Run::at_a_dialog();
    run.answer();
    run.report(State::Idle);
    assert_eq!(run.tick(), Some(reported(State::Idle)));
}

#[test]
fn a_key_at_a_pane_that_is_not_blocked_changes_nothing() {
    let mut run = Run::new();
    run.tick();
    run.start_agent();
    run.paint("ready>");
    run.until_published(Duration::from_secs(1)).unwrap();
    assert_eq!(run.answer(), None);
}

#[test]
fn a_covering_screen_is_published_and_cleared_without_a_state_change() {
    let manifest = MANIFEST
        .replace("min_engine_version = 1", "min_engine_version = 15")
        .replace("contains = [\"transcript\"]", "contains = [\"transcript\"]\nshows = \"a menu\"");
    for hooked in [false, true] {
        let mut run = Run::with_manifest(&manifest);
        run.tick();
        run.start_agent();
        run.paint("ready>");
        run.until_published(Duration::from_secs(1)).unwrap();
        if hooked {
            run.report(State::Idle);
            run.tick();
        }
        run.paint("transcript");
        let shown = run.until_published(Duration::from_secs(1)).unwrap().1;
        assert_eq!(shown.state, State::Idle);
        assert_eq!(shown.reported, hooked);
        assert_eq!(shown.prompt_covered_by.as_deref(), Some("a menu"));
        run.paint("ready>");
        let cleared = run.until_published(Duration::from_secs(1)).unwrap().1;
        assert_eq!(cleared.state, State::Idle);
        assert_eq!(cleared.prompt_covered_by, None);

        run.paint("transcript");
        run.until_published(Duration::from_secs(1)).unwrap();
        run.pane.group = Some(SHELL);
        let exited = run.until_published(Duration::from_secs(6)).unwrap().1;
        assert_eq!(exited.prompt_covered_by, None);
    }
}

// ---- a foreground command behind a permission prompt ----

/// Claude's own rules, read off what Claude Code 2.1.319 drew in a pane
/// (corpus/claude-code-2.1.319/foreground-command.txt).
mod foreground_command {
    use super::*;

    fn recorded(name: &str) -> String {
        let corpus: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../corpus/conformance/agent-detection-recorded.json"
        ))
        .unwrap();
        let case = corpus["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["name"] == name)
            .unwrap_or_else(|| panic!("the corpus has a case named {name}"));
        case["given"]["screen"].as_str().unwrap().to_string()
    }

    fn dialog() -> String {
        recorded("claude 2.1.319: a Bash permission prompt before a long foreground command")
    }

    fn command() -> String {
        recorded("claude 2.1.319: a long foreground command at work, its prompt answered")
    }

    /// A pane on Claude's real manifest, the agent identified and at the recorded prompt.
    fn at_the_permission_prompt() -> Run {
        let mut run =
            Run::with_manifest(include_str!("../../../../extras/harnesses/claude/manifest.toml"));
        run.tick();
        run.start_agent();
        run.report(State::Blocked);
        run.paint(&dialog());
        assert_eq!(
            run.until_published(Duration::from_secs(1)).unwrap().1,
            reported(State::Blocked)
        );
        run
    }

    /// The prompt was answered with something the daemon does not count as an answer (a digit,
    /// a click), and the command is running. `PermissionRequest` was the last hook to fire: an
    /// approved tool runs none until it ends, so nothing but the screen says what came of it.
    #[test]
    fn a_prompt_answered_without_a_return_gives_way_to_the_command_it_started() {
        let mut run = at_the_permission_prompt();
        let published = run.run_for(Duration::from_secs(10), Some(&command()));
        assert_eq!(published.last(), Some(&published_working()), "{published:?}");
        assert!(published.iter().all(|publication| publication.state != State::Blocked));
        assert_eq!(run.run_for(Duration::from_mins(2), Some(&command())), []);
    }

    /// `PermissionRequest` fires for an approval nobody is asked for too, while the spinner runs
    /// and no prompt ever draws.
    #[test]
    fn a_permission_report_with_no_prompt_never_reads_blocked_over_a_command() {
        let mut run =
            Run::with_manifest(include_str!("../../../../extras/harnesses/claude/manifest.toml"));
        run.tick();
        run.start_agent();
        run.paint(&command());
        assert_eq!(run.until_published(Duration::from_secs(1)).unwrap().1, published_working());
        run.report(State::Blocked);
        let published = run.run_for(Duration::from_mins(2), Some(&command()));
        assert!(published.iter().all(|publication| publication.state != State::Blocked));
    }

    /// A prompt the rules cannot read still counts, as it did: the spinner is gone from the
    /// screen it drew.
    #[test]
    fn a_permission_report_for_a_prompt_the_rules_cannot_read_still_counts() {
        let mut run =
            Run::with_manifest(include_str!("../../../../extras/harnesses/claude/manifest.toml"));
        run.tick();
        run.start_agent();
        run.paint(&command());
        run.until_published(Duration::from_secs(1)).unwrap();
        run.report(State::Blocked);
        run.paint("Approve this tool call?\n  a) once\n  b) never\n");
        let published = run.run_for(Duration::from_secs(5), None);
        assert!(
            published.iter().any(|publication| publication.state == State::Blocked),
            "{published:?}"
        );
        assert_eq!(run.run_for(Duration::from_mins(1), None), []);
    }

    fn published_working() -> Publication {
        published(Some(claude()), State::Working)
    }
}

// ---- a compaction Zeno typed ----

impl Run {
    /// Claude idle at its prompt by its own report, as its last turn's end left it.
    fn reported_idle() -> Run {
        let mut run = Run::new();
        run.tick();
        run.start_agent();
        run.paint("ready>");
        run.report(State::Idle);
        let (_, publication) = run.until_published(Duration::from_secs(1)).unwrap();
        assert_eq!((publication.state, publication.reported), (State::Idle, true));
        run
    }

    fn compact(&mut self) -> Option<Publication> {
        self.detector.compacting(self.now, self.now);
        self.tick()
    }
}

/// Claude Code fires no hook for a `/compact` typed at its prompt, so its last idle report would
/// stand over a screen at work. Taken, the compaction reads working until the screen has been
/// read at work and then idle again.
#[test]
fn a_compaction_typed_reads_working_until_its_screen_has_worked_and_rested() {
    let mut run = Run::reported_idle();
    let working = run.compact().expect("working at once");
    assert_eq!((working.state, working.reported), (State::Working, false));
    run.paint("ready> /compact");
    assert_eq!(run.tick(), None, "the prompt it was typed at, before the harness began");
    run.paint("busy compacting");
    assert_eq!(run.tick(), None);
    run.paint("ready>");
    let rested = run.until_published(Duration::from_secs(1)).expect("idle again").1;
    assert_eq!(rested.state, State::Idle);
}

#[test]
fn a_compaction_typed_ends_with_a_report_or_a_context_change() {
    let mut run = Run::reported_idle();
    run.compact();
    run.detector.context_changed();
    assert_eq!(run.tick().map(|publication| publication.state), Some(State::Idle));

    run.compact();
    run.report(State::Idle);
    assert_eq!(run.tick().map(|publication| publication.state), Some(State::Idle));
}

#[test]
fn a_compaction_never_seen_to_finish_reads_idle_after_the_cap() {
    let mut run = Run::reported_idle();
    let taken = run.now;
    run.compact();
    let (_, publication) = run.until_published(COMPACTION_CAP * 2).expect("idle again");
    assert_eq!(publication.state, State::Idle);
    assert!(run.now - taken >= COMPACTION_CAP);
}

/// Without an idle report standing over the screen, the rules already read what the agent does;
/// a report after the line was typed says what came of it.
#[test]
fn a_compaction_is_noted_only_over_an_idle_report_from_before_it() {
    let mut run = Run::new();
    run.tick();
    assert_eq!(run.compact(), None, "no agent");
    run.start_agent();
    run.paint("ready>");
    run.until_published(Duration::from_secs(1));
    assert_eq!(run.compact(), None, "no report");

    let mut run = Run::reported_idle();
    let typed = run.now;
    run.pass(Duration::from_millis(100));
    run.report(State::Working);
    run.tick();
    run.report(State::Idle);
    run.tick();
    run.detector.compacting(typed, run.now);
    assert_eq!(run.tick(), None, "the agent reported since");
}
