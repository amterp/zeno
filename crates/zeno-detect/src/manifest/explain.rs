//! What a manifest made of one screen, rule by rule, for a person working out why a pane reads
//! the state it does or writing a manifest of their own.
//!
//! Nothing here decides anything. The verdict is [`Manifest::read`]'s and the prompt is
//! [`Manifest::prompt`]'s, called as detection calls them; what is added is each rule's own
//! match and each region's text, read with the same calls the evaluator makes on the input the
//! verdict was reached on.

use super::{Detection, Input, Manifest, Pass, Prompt, Screen};
use crate::State;

/// A manifest's reading of one screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explanation {
    /// The verdict, as detection reaches it.
    pub detection: Detection,
    /// What of the input the verdict was reached on: when it is the screen alone, the rules'
    /// matches and the regions' text are of the screen alone too.
    pub pass: Pass,
    /// What the prompt holds, when the screen is the agent idle at it.
    pub prompt: Option<Prompt>,
    /// What the prompt holds, when the screen is the agent at work with its prompt showing.
    pub prompt_at_work: Option<Prompt>,
    /// The 1-based viewport rows that contribute draft text to the prompt.
    pub draft_rows: Vec<usize>,
    /// Every rule, in the manifest's order.
    pub rules: Vec<RuleReading>,
    /// Which of [`Explanation::rules`] decided the verdict, by position: two rules can share an
    /// id.
    pub decided: Option<usize>,
    /// Every region a rule reads, in the order rules first name it.
    pub regions: Vec<RegionText>,
}

/// One rule, and whether it matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleReading {
    pub id: String,
    pub state: State,
    pub priority: i32,
    pub region: String,
    pub matched: bool,
    pub visible: bool,
    pub skip_state_update: bool,
    /// What an idle agent is waiting on, for a rule that only says that and never decides.
    pub waiting: Option<String>,
}

/// A region's name and the text it slices from the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionText {
    pub name: String,
    pub text: String,
}

impl Manifest {
    /// What this manifest makes of `input`, rule by rule. `typed` is the screen as typed, as
    /// [`Manifest::prompt`] takes it.
    pub fn explain(&self, input: Input<'_>, typed: &str) -> Explanation {
        let (detection, pass) = self.read(input);
        let read = match pass {
            Pass::ScreenAlone => input.screen_alone(),
            Pass::WithOsc => input,
        };
        let mut screen = Screen::new(read, &self.regions);
        let decided = self
            .decide(&mut screen, true)
            .and_then(|decided| self.rules.iter().position(|rule| std::ptr::eq(rule, decided)));
        let rules = self
            .rules
            .iter()
            .map(|rule| RuleReading {
                id: rule.id.clone(),
                state: rule.state,
                priority: rule.priority,
                region: rule.region_name.clone(),
                matched: rule.gate.matches_text(screen.slice(rule.region, true)),
                visible: rule.visible,
                skip_state_update: rule.skip_state_update,
                waiting: rule.waiting.clone(),
            })
            .collect();
        let mut regions: Vec<RegionText> = Vec::new();
        let read = self.rules.iter().flat_map(|rule| {
            std::iter::once((rule.region_name.as_str(), rule.region))
                .chain(rule.prompt_region_name.as_deref().zip(rule.prompt_region))
        });
        for (name, region) in read {
            if !regions.iter().any(|seen| seen.name == name) {
                let text = screen.slice(region, true).to_string();
                regions.push(RegionText { name: name.to_string(), text });
            }
        }
        let mut draft_rows = Vec::new();
        let prompt = self.idle_prompt(input, typed, Some(&mut draft_rows));
        let prompt_at_work = self.working_prompt(input, typed, false, Some(&mut draft_rows));
        Explanation { detection, pass, prompt, prompt_at_work, draft_rows, rules, decided, regions }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWER: &str = r#"
id = "tally"

[[rules]]
id = "viewer"
state = "unknown"
region = "bottom_non_empty_lines(1)"
contains = ["viewer"]
skip_state_update = true

[[rules]]
id = "busy"
state = "working"
priority = 5
region = "osc_title"
contains = ["busy"]

[[rules]]
id = "ready"
state = "blocked"
region = "bottom_non_empty_lines(1)"
contains = ["never drawn"]

[[rules]]
id = "ready"
state = "idle"
region = "bottom_non_empty_lines(1)"
contains = ["ready"]
"#;

    #[test]
    fn a_screen_to_wait_out_is_read_without_its_title() {
        let manifest = Manifest::parse(VIEWER).unwrap();
        let input = Input { screen: "viewer\n", title: "busy", progress: "" };
        let explanation = manifest.explain(input, input.screen);
        assert_eq!(explanation.pass, Pass::ScreenAlone);
        assert_eq!(explanation.detection.rule.as_deref(), Some("viewer"));
        let busy = explanation.rules.iter().find(|rule| rule.id == "busy").unwrap();
        assert!(!busy.matched, "the title was not read");

        let input = Input { screen: "ready\n", title: "busy", progress: "" };
        let explanation = manifest.explain(input, input.screen);
        assert_eq!(explanation.pass, Pass::WithOsc);
        assert_eq!(explanation.detection.rule.as_deref(), Some("busy"));
    }

    #[test]
    fn of_two_rules_with_one_id_only_the_one_that_decided_is_marked() {
        let manifest = Manifest::parse(VIEWER).unwrap();
        let input = Input { screen: "ready\n", ..Input::default() };
        let explanation = manifest.explain(input, input.screen);
        let decided = explanation.decided.map(|at| explanation.rules[at].state);
        assert_eq!(decided, Some(State::Idle));
    }
}
