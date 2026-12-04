//! What a manifest made of one screen, rule by rule, for a person working out why a pane reads
//! the state it does or writing a manifest of their own.
//!
//! Nothing here decides anything. The verdict is [`Manifest::evaluate`]'s and the prompt is
//! [`Manifest::prompt`]'s, called as detection calls them; what is added is each rule's own
//! match and each region's text, read with the same calls the evaluator makes.

use super::{Detection, Input, Manifest, Prompt, Screen};
use crate::State;

/// A manifest's reading of one screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explanation {
    /// The verdict, as detection reaches it.
    pub detection: Detection,
    /// What the prompt holds, when the screen is the agent idle at it.
    pub prompt: Option<Prompt>,
    /// What the prompt holds, when the screen is the agent at work with its prompt showing.
    pub prompt_at_work: Option<Prompt>,
    /// Every rule, in the manifest's order.
    pub rules: Vec<RuleReading>,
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
        let mut screen = Screen::new(input, &self.regions);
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
        Explanation {
            detection: self.evaluate(input),
            prompt: self.prompt(input, typed),
            prompt_at_work: self.prompt_at_work(input, typed),
            rules,
            regions,
        }
    }
}
