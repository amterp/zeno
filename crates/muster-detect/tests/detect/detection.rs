//! The built-in manifests, judged against the screens their authors wrote them for. Cases and
//! their reasoning live in corpus/conformance/agent-detection*.json.

use conformance::{CaseError, Conformance, fields};
use muster_detect::{Agent, Input, Manifests, Prompt, State};
use serde_json::{Value, json};

fn detect(manifests: &Manifests, given: &Value, include_prompt: bool) -> Result<Value, CaseError> {
    let text = |key: &str| given.get(key).and_then(Value::as_str).unwrap_or("");
    let agent = given
        .get("agent")
        .and_then(Value::as_str)
        .map(Agent::new)
        .ok_or_else(|| CaseError::new("the case names no agent"))?;
    let input = Input { screen: text("screen"), title: text("title"), progress: text("progress") };
    let detection = manifests.detect(Some(&agent), input);
    let prompt = include_prompt.then(|| {
        let typed = given["typed"].as_str().unwrap_or(input.screen);
        // As the daemon reads it before a ring: an agent at work's prompt takes an urgent one.
        let read = manifests.prompt(&agent, input, typed);
        prompt_value(read.or_else(|| manifests.prompt_at_work(&agent, input, typed)))
    });
    Ok(fields([
        ("state", Some(json!(detection.state.as_str()))),
        ("rule", detection.rule.map(|rule| json!(rule))),
        ("visible", detection.visible.then_some(json!(true))),
        ("skipStateUpdate", detection.skip_state_update.then_some(json!(true))),
        ("waiting", detection.waiting.map(|waiting| json!(waiting))),
        ("prompt", prompt),
    ]))
}

fn prompt_value(prompt: Option<Prompt>) -> Value {
    match prompt {
        Some(Prompt::Empty) => json!(""),
        Some(Prompt::Holds(text)) => json!(text),
        None => Value::Null,
    }
}

#[test]
fn bundled_manifest_conformance() {
    let manifests = crate::shipped();
    let corpus = Conformance::load("agent-detection.json");
    let ran = corpus.run(|given| detect(&manifests, given, false));
    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

#[test]
fn recorded_screen_conformance() {
    let manifests = crate::shipped();
    let corpus = Conformance::load("agent-detection-recorded.json");
    // A recorded case knows the state the agent was in, or that its screen is one to wait out,
    // and what it was waiting on, and nothing about which rule saw it.
    let ran = corpus.run_cases(|case| {
        let detected = detect(&manifests, &case.given, case.expect.get("prompt").is_some())?;
        Ok(fields([
            ("state", detected.get("state").cloned()),
            ("skipStateUpdate", detected.get("skipStateUpdate").cloned()),
            ("waiting", detected.get("waiting").cloned()),
            ("prompt", detected.get("prompt").cloned()),
        ]))
    });
    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

#[test]
fn claude_background_waits_leave_the_composer_available() {
    let manifests = crate::shipped();
    let agent = Agent::new("claude");
    let screens = [
        include_str!("../../../../corpus/claude-code-2.1.347/waiting-workflow.txt"),
        include_str!("../../../../corpus/claude-code-2.1.347/waiting-wrapped.txt"),
        include_str!("../../../../corpus/claude-code-2.1.347/waiting-with-hint.txt"),
    ];
    for title in ["Example session", "◑ Example session"] {
        let actual = screens.map(|screen| {
            let input = Input { screen, title, progress: "4;3;" };
            let detection = manifests.detect(Some(&agent), input);
            let prompt = manifests.prompt(&agent, input, screen);
            (detection.state, detection.waiting, prompt)
        });
        let expected = screens
            .map(|_| (State::Idle, Some("its background agents".to_string()), Some(Prompt::Empty)));
        assert_eq!(actual, expected);
    }
}

#[test]
fn claude_background_wait_ends_when_turn_output_follows_it() {
    let manifests = crate::shipped();
    let agent = Agent::new("claude");
    let screen = include_str!("../../../../corpus/claude-code-2.1.347/waiting-with-hint.txt")
        .replace("ctrl+y to paste deleted text", "⏺ Done.");
    let detection = manifests.detect(
        Some(&agent),
        Input { screen: &screen, title: "Example session", progress: "4;3;" },
    );
    assert_eq!(detection.state, State::Idle);
    assert_eq!(detection.waiting, None);
}

#[test]
fn recorded_antigravity_screens_and_prompts() {
    let manifests = crate::shipped();
    let agent = Agent::new("agy");
    let corpus = Conformance::load("agent-detection-agy.json");
    let ran = corpus.run(|given| {
        let text = |key: &str| given.get(key).and_then(Value::as_str).unwrap_or("");
        let input =
            Input { screen: text("screen"), title: text("title"), progress: text("progress") };
        let typed = given["typed"].as_str().unwrap_or(input.screen);
        let detected = manifests.detect(Some(&agent), input);
        let prompt = manifests
            .prompt(&agent, input, typed)
            .or_else(|| manifests.prompt_at_work(&agent, input, typed));
        Ok(fields([
            ("state", Some(json!(detected.state.as_str()))),
            ("skipStateUpdate", detected.skip_state_update.then_some(json!(true))),
            ("waiting", detected.waiting.map(Value::String)),
            ("prompt", Some(prompt_value(prompt))),
        ]))
    });
    assert_eq!(ran, corpus.cases.len());
    assert!(ran > 0);
}

/// An explanation adds each rule's own match to detection's verdict and never disagrees with
/// it: the deciding rule matched, and no rule that decides outranks it, on every screen the
/// corpus holds.
#[test]
fn an_explanation_agrees_with_the_verdict_on_every_recorded_screen() {
    let manifests = crate::shipped();
    let mut explained = 0;
    for file in
        ["agent-detection.json", "agent-detection-recorded.json", "agent-detection-agy.json"]
    {
        for case in Conformance::load(file).cases {
            let text = |key: &str| case.given.get(key).and_then(Value::as_str).unwrap_or("");
            let Some(agent) = case.given.get("agent").and_then(Value::as_str) else {
                continue;
            };
            let agent = Agent::new(agent);
            let input =
                Input { screen: text("screen"), title: text("title"), progress: text("progress") };
            let typed = case.given.get("typed").and_then(Value::as_str).unwrap_or(input.screen);
            let explanation =
                manifests.explain(&agent, input, typed).expect("a built-in agent's manifest");
            assert_eq!(
                (explanation.detection.clone(), explanation.pass),
                manifests.read(Some(&agent), input),
                "{}",
                case.name
            );
            assert_eq!(explanation.prompt, manifests.prompt(&agent, input, typed), "{}", case.name);
            let deciding = explanation.rules.iter().filter(|rule| rule.waiting.is_none());
            let top = deciding.filter(|rule| rule.matched).map(|rule| rule.priority).max();
            let decided = explanation.decided.map(|at| &explanation.rules[at]);
            assert_eq!(
                decided.map(|rule| &rule.id),
                explanation.detection.rule.as_ref(),
                "{}: the rule marked is the one named",
                case.name
            );
            if let Some(decided) = decided {
                assert!(decided.matched, "{}: {} decided without matching", case.name, decided.id);
                assert_eq!(
                    Some(decided.priority),
                    top,
                    "{}: {} is outranked",
                    case.name,
                    decided.id
                );
            } else {
                assert_eq!(top, None, "{}: a rule matched and none decided", case.name);
            }
            for rule in &explanation.rules {
                assert!(
                    explanation.regions.iter().any(|region| region.name == rule.region),
                    "{}: {} reads a region the explanation leaves out",
                    case.name,
                    rule.region
                );
            }
            explained += 1;
        }
    }
    assert!(explained > 100, "only {explained} screens explained");
}
