//! A turn that ended with no hook to say so, under a status line that repaints every second, on
//! the manifests Zeno ships and screens recorded from the harnesses they read.

use std::sync::LazyLock;

use serde_json::Value;

use super::*;

const LONGER_THAN_QUIET: Duration = Duration::from_secs(13);

/// Compiled once, which takes longer than any replay here.
fn shipped() -> &'static Manifests {
    static SHIPPED: LazyLock<Manifests> = LazyLock::new(crate::manifests::shipped_in_checkout);
    &SHIPPED
}

fn corpus(text: &str) -> Vec<Value> {
    let corpus: Value = serde_json::from_str(text).unwrap();
    corpus["cases"].as_array().unwrap().clone()
}

fn recorded() -> Vec<Value> {
    let mut cases =
        corpus(include_str!("../../../../../corpus/conformance/agent-detection-recorded.json"));
    cases
        .extend(corpus(include_str!("../../../../../corpus/conformance/agent-detection-agy.json")));
    cases
}

fn prompts() -> Vec<Value> {
    corpus(include_str!("../../../../../corpus/conformance/agent-prompt.json"))
}

fn named(cases: &[Value], name: &str) -> Screen {
    let case = cases.iter().find(|case| case["name"] == name);
    Screen::of(case.unwrap_or_else(|| panic!("the corpus has a case named {name}")))
}

#[derive(Clone)]
struct Screen {
    drawn: String,
    typed: String,
    title: String,
    progress: String,
}

impl Screen {
    fn of(case: &Value) -> Screen {
        let given = |key: &str| case["given"][key].as_str();
        let drawn = given("screen").unwrap_or_default().trim_end().to_string();
        Screen {
            typed: given("typed").map_or_else(|| drawn.clone(), str::to_string),
            drawn,
            title: given("title").unwrap_or_default().to_string(),
            progress: given("progress")
                .filter(|text| !text.is_empty())
                .unwrap_or("4;0;")
                .to_string(),
        }
    }

    /// Both views changed the same way.
    fn map(&self, change: impl Fn(&str) -> String) -> Screen {
        Screen { drawn: change(&self.drawn), typed: change(&self.typed), ..self.clone() }
    }

    /// The screen as its status line's clock redraws it.
    fn at(&self, second: u64) -> Screen {
        self.map(|text| {
            if text.contains("[12:34:56]") {
                text.replace("[12:34:56]", &format!("[12:00:{second:02}]"))
            } else {
                format!("{}\n  12:00:{second:02}", text.trim_end())
            }
        })
    }
}

struct Turn {
    run: Run,
    agent: Agent,
    second: u64,
}

impl Turn {
    /// A pane whose agent the rules read at work on `working`, and which then reported working.
    fn begun(harness: &'static str, working: &Screen) -> Turn {
        let mut turn = Turn::unread(harness);
        turn.show(working);
        turn.run.run_for(Duration::from_secs(1), None);
        turn.report();
        turn
    }

    /// A pane whose agent reported working before the rules read any screen.
    fn unread(harness: &'static str) -> Turn {
        let mut run = Run::new();
        run.manifests = shipped().clone();
        run.processes.agent = harness;
        run.tick();
        run.pane.group = Some(AGENT_GROUP);
        run.tick();
        run.settle();
        let mut turn = Turn { run, agent: Agent::new(harness), second: 0 };
        turn.report();
        turn
    }

    fn report(&mut self) {
        self.run.detector.report(self.agent.clone(), State::Working, self.run.now);
    }

    fn show(&mut self, screen: &Screen) {
        let pane = &mut self.run.pane;
        pane.typed = Some(screen.typed.clone());
        pane.progress.clone_from(&screen.progress);
        if pane.title != screen.title {
            pane.set_title(&screen.title);
        }
        self.run.paint(&screen.drawn);
    }

    /// Shows `screen` for `span`, its clock moving each second.
    fn sit(&mut self, screen: &Screen, span: Duration) {
        for _ in 0..span.as_secs() {
            self.second += 1;
            self.show(&screen.at(self.second));
            self.run.run_for(Duration::from_secs(1), None);
        }
    }

    fn reads_working_by_report(&mut self) -> bool {
        let now = self.run.now;
        let read = self.run.detector.effective(now, &self.run.manifests).unwrap();
        read.state == State::Working && read.reported
    }
}

fn claude_at_work() -> Screen {
    Screen {
        progress: "4;3;".to_string(),
        ..named(&recorded(), "claude 2.1.283: working on a request")
    }
}

/// Streaming text with a draft typed, and nothing but its progress to say it is at work.
fn claude_streaming() -> Screen {
    named(
        &prompts(),
        "claude 2.1.347: streaming text with a draft in its prompt, the box holds the draft",
    )
}

fn without_the_draft(screen: &Screen) -> Screen {
    screen.map(|text| text.replace("a draft I am typing", ""))
}

fn claude_idle() -> Screen {
    named(&prompts(), "claude 2.1.347: idle after a turn in a 24-column pane")
}

#[test]
fn a_stalled_claude_stream_with_progress_disabled_keeps_the_report() {
    let frame = |text: &str| Screen {
        drawn: text.trim_end().to_string(),
        typed: text.trim_end().to_string(),
        title: String::new(),
        progress: String::new(),
    };
    let working = frame(include_str!(
        "../../../../../corpus/claude-code-2.1.347/progress-disabled-working.txt"
    ));
    let stalled = frame(include_str!(
        "../../../../../corpus/claude-code-2.1.347/progress-disabled-stalled.txt"
    ));
    let mut turn = Turn::begun("claude", &working);
    for second in 27..40 {
        turn.show(&stalled.map(|text| text.replace("17:55:27", &format!("17:55:{second}"))));
        turn.run.run_for(Duration::from_secs(1), None);
    }
    assert!(turn.reads_working_by_report());
    turn.run.run_for(LONGER_THAN_QUIET, None);
    assert!(!turn.reads_working_by_report(), "the older rule still expires a quiet report");
}

/// Whether a recorded screen is the agent idle at an empty prompt with some of its turn above it
/// and no progress running, which is all that may end a working report.
fn turn_has_ended(case: &Value) -> bool {
    let screen = Screen::of(case);
    let expect = &case["expect"];
    let carets = screen.drawn.lines().filter(|row| row.starts_with(['❯', '›', '>'])).count();
    let only_the_prompt_box = carets == 1
        && (screen.drawn.starts_with('›')
            || screen.drawn.lines().next().is_some_and(|row| row.ends_with('─')));
    let at_empty_prompt = if let Some(at_prompt) = expect.get("atPrompt") {
        at_prompt == true && expect.get("holds").is_none() && expect["whileWorking"] != true
    } else if let Some(held) = expect.get("prompt") {
        expect["state"] == "idle" && held == ""
    } else {
        let agent = Agent::new(case["given"]["agent"].as_str().unwrap());
        let (title, progress) = (&screen.title, &screen.progress);
        let input = Input { screen: &screen.drawn, title, progress };
        expect["state"] == "idle"
            && shipped().prompt(&agent, input, &screen.typed) == Some(Prompt::Empty)
    };
    at_empty_prompt && !only_the_prompt_box && !screen.progress.starts_with("4;3")
}

/// Replays every screen recorded from `harness` after progress has run, using a clear for
/// recordings without progress of their own so the prompt decides whether the report ends.
fn only_an_ended_turn_ends_the_report(harness: &'static str) {
    let recorded = recorded();
    let of_harness = |case: &&Value| case["given"]["agent"] == harness;
    let mut at_work = recorded
        .iter()
        .filter(of_harness)
        .find(|case| case["expect"]["state"] == "working")
        .map(Screen::of)
        .unwrap();
    at_work.progress = "4;3;".to_string();
    let (mut ended, mut kept, mut wrong) = (0, 0, Vec::new());
    for case in recorded.iter().chain(&prompts()).filter(of_harness) {
        let mut turn = Turn::begun(harness, &at_work);
        turn.sit(&Screen::of(case), LONGER_THAN_QUIET);
        let ends = turn.run.detector.carried(turn.run.now).report.is_none();
        if ends != turn_has_ended(case) {
            wrong.push(format!("{}, ended: {ends}", case["name"]));
        }
        *(if ends { &mut ended } else { &mut kept }) += 1;
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(ended > 0 && kept > 0, "{harness}: {ended} ended, {kept} kept");
}

#[test]
fn only_an_ended_turn_ends_claudes_working_report() {
    only_an_ended_turn_ends_the_report("claude");
}

#[test]
fn only_an_ended_turn_ends_codexs_working_report() {
    only_an_ended_turn_ends_the_report("codex");
}

#[test]
fn only_an_ended_turn_ends_opencodes_working_report() {
    only_an_ended_turn_ends_the_report("opencode");
}

#[test]
fn only_an_ended_turn_ends_antigravitys_working_report() {
    only_an_ended_turn_ends_the_report("agy");
}

/// The 8-row recording cut to its prompt box, as a pane three rows shorter draws it, with the
/// prompt empty: nothing says whether a turn is running.
#[test]
fn a_pane_too_short_to_show_its_turn_keeps_the_report() {
    let recorded = recorded();
    let short =
        named(&recorded, "claude 2.1.347: at work in an 8-row pane with a draft in its prompt")
            .map(|text| {
                let top = text.find("\n──").unwrap();
                text[top..].replace("draft here", "")
            });
    let mut turn = Turn::begun("claude", &claude_at_work());
    turn.sit(&short, LONGER_THAN_QUIET);
    assert!(turn.reads_working_by_report());
}

#[test]
fn a_turn_that_moves_above_its_prompt_keeps_the_report() {
    let mut turn = Turn::begun("claude", &claude_at_work());
    let idle = claude_idle();
    for word in 0..3 {
        let streamed = idle.map(|text| format!("⏺ word {word}\n{text}"));
        turn.sit(&streamed, Duration::from_secs(8));
        assert!(turn.reads_working_by_report(), "after word {word}");
    }
    turn.sit(&idle, LONGER_THAN_QUIET);
    assert!(!turn.reads_working_by_report());
}

#[test]
fn a_draft_keeps_the_report_until_it_is_cleared() {
    let mut turn = Turn::begun("claude", &claude_at_work());
    let drafting = Screen { progress: "4;0;".to_string(), ..claude_streaming() };
    turn.sit(&drafting, Duration::from_secs(38));
    assert!(turn.reads_working_by_report(), "with the draft");
    turn.sit(&without_the_draft(&drafting), Duration::from_secs(8));
    assert!(turn.reads_working_by_report(), "the wait starts once the draft is gone");
    turn.sit(&without_the_draft(&drafting), Duration::from_secs(5));
    assert!(!turn.reads_working_by_report());
}

/// A narrow pane cuts the footer's `esc to interrupt`, which leaves a stream looking like this one
/// without its draft.
#[test]
fn progress_still_running_keeps_the_report_of_a_stalled_stream() {
    let stalled = without_the_draft(&claude_streaming());
    let mut turn = Turn::begun("claude", &claude_at_work());
    turn.sit(&stalled, Duration::from_secs(40));
    assert!(turn.reads_working_by_report());
    turn.sit(&Screen { progress: "4;0;".to_string(), ..stalled }, LONGER_THAN_QUIET);
    assert!(!turn.reads_working_by_report());
}

#[test]
fn a_turn_that_moves_as_its_prompt_is_read_keeps_the_report() {
    let idle = claude_idle();
    let mut turn = Turn::begun("claude", &claude_at_work());
    turn.sit(&idle, Duration::from_secs(8));
    let moved = idle.map(|text| format!("⏺ a new word\n{text}"));
    turn.run.pane.drawn_before_cells = Some(moved.at(59).drawn);
    turn.sit(&idle, Duration::from_secs(4));
    assert!(turn.run.pane.drawn_before_cells.is_none(), "the cells were read");
    assert!(turn.reads_working_by_report());
}

/// What QUIET was written for: a harness update changes its spinner, and the report is all that
/// is left to say the agent is working.
#[test]
fn rules_that_never_read_the_agent_at_work_leave_its_report_alone() {
    let mut turn = Turn::unread("claude");
    let prompt_with_progress = Screen { progress: "4;3;".to_string(), ..claude_idle() };
    turn.sit(&prompt_with_progress, Duration::from_secs(1));
    turn.sit(&claude_idle(), Duration::from_secs(40));
    assert!(turn.reads_working_by_report());
}

#[test]
fn a_menu_or_a_newer_report_starts_the_wait_over() {
    let menu = named(&recorded(), "claude 2.1.283: the /hooks menu");
    let idle = claude_idle();
    let most = Duration::from_secs(7);
    for covered in [true, false] {
        let mut turn = Turn::begun("claude", &claude_at_work());
        turn.sit(&idle, most);
        if covered {
            turn.sit(&menu, Duration::from_secs(1));
        } else {
            turn.report();
        }
        turn.sit(&idle, most);
        assert!(turn.reads_working_by_report(), "covered: {covered}");
        turn.sit(&idle, most);
        assert!(!turn.reads_working_by_report(), "covered: {covered}");
    }
}

#[test]
fn a_handoff_without_progress_history_falls_back_to_output_quiet() {
    let mut turn = Turn::begun("claude", &claude_at_work());
    turn.run.run_for(Duration::from_secs(1), None);
    let idle = claude_idle();
    turn.sit(&idle, Duration::from_secs(5));
    let run = &mut turn.run;
    let carried = run.detector.carried(run.now);
    run.detector = Detector::resumed(SHELL, carried, run.now, run.machine, run.pane.title_writes);
    turn.sit(&idle, LONGER_THAN_QUIET);
    assert!(turn.reads_working_by_report());
    turn.run.run_for(LONGER_THAN_QUIET, None);
    assert!(!turn.reads_working_by_report());
}
