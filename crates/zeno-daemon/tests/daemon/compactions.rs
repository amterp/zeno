//! An agent's context compacted at its prompt (MIP-5, section 10; Fencil:
//! harness-session-prompt-commands). The agent is the harness's
//! fake, under a manifest whose `[session] compact` is `/compact {pasted_focus}`: it writes
//! down every line it reads, so what the daemon typed into it is on disk. Its context reaches the
//! daemon as a report, as Claude Code's statusline sends it.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use prost::Message as _;
use serde_json::{Map, Value as Json, json};

use crate::plugins::{logged_by, submission};
use crate::support::*;

/// How long nothing may have been typed into a pane before the daemon types into it.
const QUIET: Duration = Duration::from_secs(3);

/// How long after typing a line the daemon looks to see whether its agent took it.
const SETTLE: Duration = Duration::from_secs(1);

/// How long before the compaction plugin posts again a nudge that was not posted.
const NUDGE_RETRIED: Duration = Duration::from_mins(1);

/// How long detection leaves an agent's screen unjudged when it starts reading it.
const STARTUP_GRACE: Duration = Duration::from_secs(3);
const COMPACT_TEXT_BYTES: usize = 64 * 1024;

struct Pane {
    daemon: Daemon,
    control: Control,
}

#[test]
fn a_reader_of_protocol_1_19_reads_the_pane_with_no_queued_compaction() {
    #[derive(Clone, prost::Message)]
    struct Pane119 {
        #[prost(string, tag = "1")]
        pane: String,
        #[prost(string, optional, tag = "2")]
        label: Option<String>,
        #[prost(string, tag = "3")]
        cwd: String,
        #[prost(string, optional, tag = "6")]
        agent: Option<String>,
        #[prost(int32, tag = "20")]
        pending_compaction: i32,
    }

    let mut p1 = Pane::with_an_agent();
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Rename(proto::pane_request::Rename {
            pane: "p1".to_string(),
            name: Some("build".to_string()),
        })),
        proto::Outcome::Done,
    );
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    assert_eq!(p1.compact(None), proto::Outcome::Done);
    let current = p1.record();
    assert_eq!(current.pending, [i32::from(proto::PanePending::Compaction)]);
    let legacy = Pane119::decode(current.encode_to_vec().as_slice()).unwrap();
    assert_eq!(legacy.pane, "p1");
    assert_eq!(legacy.label.as_deref(), Some("build"));
    assert_eq!(legacy.agent.as_deref(), Some("claude"));
    assert_eq!(legacy.cwd, canonical(&p1.daemon.root().join("home")).display().to_string());
    assert_eq!(legacy.pending_compaction, 0);
}

impl Pane {
    /// A daemon whose clock the test holds, with the fake agent idle in pane `p1`.
    fn with_an_agent() -> Pane {
        let daemon = Daemon::start_held();
        let mut control = daemon.connect();
        make(&mut control, create("p1", in_new_tab("t1")));
        daemon.run_agent("p1");
        Pane { daemon, control }
    }

    /// Has enough time pass for the daemon to type a line that it wants to, and to type it again,
    /// and returns the number of the last line in its log.
    fn would_have_typed(&self) -> u64 {
        self.daemon.advance(QUIET);
        self.daemon.advance(QUIET)
    }

    /// How many compactions, clears and prompts to follow them the daemon had typed by the line
    /// of its log numbered `last`.
    fn typed(&self, last: u64) -> usize {
        following(&self.daemon).count_logged(last, &[r#""event":"daemon.compact.typed""#])
    }

    /// Waits until the agent has painted what it made of the last line it read. `/compact` and
    /// `/rename` with `work` in them, and `rest`, it acts on without painting its screen again.
    fn until_painted(&mut self) {
        let unpainted =
            |line: &String| line == "rest" || line.starts_with('/') && line.contains("work");
        let lines = self.heard().iter().filter(|line| !unpainted(line)).count();
        let tick = format!("tick {lines}");
        let heard_file = self.heard_file();
        let control = RefCell::new(&mut self.control);
        until(
            &format!("pane p1 to show {tick:?}"),
            || read_text(&mut control.borrow_mut(), "p1", 0, 0).text.contains(&tick),
            || {
                format!(
                    "What the fake agent read\n{:?}\n{}\n{}",
                    std::fs::read_to_string(&heard_file),
                    screen_text(&mut control.borrow_mut(), "p1"),
                    zeno_harness::descendant_process_states()
                )
            },
        );
    }

    fn compact(&mut self, focus: Option<&str>) -> proto::Outcome {
        self.compact_then(focus, None).outcome()
    }

    /// Asks for `p1`'s agent to be compacted, keeping `focus`, and then given `then`.
    fn compact_then(&mut self, focus: Option<&str>, then: Option<&str>) -> Asked {
        let compact = proto::pane_request::Compact {
            pane: "p1".to_string(),
            focus: focus.map(str::to_string),
            then: then.map(str::to_string),
            guards: None,
        };
        self.control.ask(pane(proto::pane_request::Request::Compact(compact)))
    }

    /// Pushes `compact_at` for every agent, or no thresholds at all, as an app pushes
    /// `[plugins.compaction]`.
    fn compact_at(&mut self, percent: Option<f32>) {
        let root = percent.map(|percent| json!(percent.round()));
        self.rules(Rules { root: thresholds(root, None), ..Rules::default() });
    }

    /// Pushes the `compaction` plugin's settings placed as `config.toml` places them.
    fn rules(&mut self, rules: Rules) {
        let table = |thresholds: Option<Map<String, Json>>| json!({ "compaction": thresholds });
        let mut placed = Map::new();
        if let Some(root) = rules.root {
            placed.insert("plugins".to_string(), table(Some(root)));
        }
        if !rules.harnesses.is_empty() {
            let harnesses = rules
                .harnesses
                .into_iter()
                .map(|harness| (harness.name, table(harness.thresholds)))
                .collect();
            placed.insert("harness".to_string(), Json::Object(harnesses));
        }
        let directories: Vec<Json> = rules
            .directories
            .into_iter()
            .map(|block| json!({ "path": block.path, "plugins": table(block.thresholds) }))
            .collect();
        if !directories.is_empty() {
            placed.insert("directory".to_string(), Json::Array(directories));
        }
        let push = proto::session_request::SetPlugins {
            settings_json: Json::Object(placed).to_string(),
            ..Default::default()
        };
        let asked = self.control.ask(session(proto::session_request::Request::SetPlugins(push)));
        assert!(
            matches!(asked.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo),
            "the thresholds were refused: {}",
            asked.answer.reason
        );
    }

    /// Sets `p1`'s own thresholds, each left as it is when none, as `zeno pane compaction`
    /// does.
    fn own(&mut self, compact_at: Option<Json>, nudge_at: Option<Json>) {
        let set_json = [("compact_at", compact_at), ("nudge_at", nudge_at)]
            .into_iter()
            .filter_map(|(key, value)| Some((key.to_string(), value?.to_string())))
            .collect();
        let set = proto::pane_request::SetPluginSettings {
            pane: "p1".to_string(),
            plugin: "compaction".to_string(),
            set_json,
            unset: Vec::new(),
        };
        expect(
            &mut self.control,
            pane(proto::pane_request::Request::SetPluginSettings(set)),
            proto::Outcome::Done,
        );
    }

    /// `p1`'s own `compaction` settings, as its record holds them.
    fn own_thresholds(&mut self) -> Option<Json> {
        let own = self.record().plugin_settings.remove("compaction")?;
        Some(serde_json::from_str(&own).expect("a pane's own settings are JSON"))
    }

    fn record(&mut self) -> proto::Pane {
        let records = snapshot(&mut self.control).panes;
        records.into_iter().find(|record| record.pane == "p1").expect("p1 is open")
    }

    /// The percent `p1` is compacted at and what set it, then the same for its nudge.
    fn applied(&mut self) -> [(Option<u32>, proto::ThresholdSource); 2] {
        let applied = self.record().compaction.expect("the daemon says what applies");
        [applied.compact_at, applied.nudge_at].map(|threshold| {
            let threshold = threshold.unwrap_or_default();
            (threshold.percent, threshold.source())
        })
    }

    /// The wakes typed into the agent for messages from `@zeno`, which is how a nudge
    /// reaches it, each once: a wake says which messages are new, so a message rung again, as a
    /// daemon rings what it took over unread, is the same line, and another message is not.
    fn nudges_heard(&self) -> Vec<String> {
        let mut heard: Vec<String> = Vec::new();
        for line in std::fs::read_to_string(self.heard_file()).unwrap_or_default().lines() {
            let rung = line.contains("[zeno] ") && line.contains("from @zeno");
            if rung && !heard.iter().any(|known| known == line) {
                heard.push(line.to_string());
            }
        }
        heard
    }

    /// The nudges the compaction plugin has posted to the agent, in the group named for its
    /// callsign. Unlike [`Pane::nudges_heard`], a nudge counts before it is rung.
    fn nudges_posted(&mut self) -> usize {
        use proto::msg_answer::entry::What;
        let callsign = self.record().callsign.expect("p1 has a callsign");
        crate::claude_code_wake_socket::entries_of(&mut self.control, &callsign)
            .into_iter()
            .filter(|entry| {
                matches!(&entry.what, Some(What::Post(message))
                    if message.author == "@zeno"
                        && message.via_plugin.as_deref() == Some("compaction"))
            })
            .count()
    }

    fn until_posted(&mut self, nudges: usize) {
        until_some(&format!("{nudges} nudges to be posted"), || {
            (self.nudges_posted() >= nudges).then_some(())
        });
    }

    fn until_nudged(&self, times: usize) {
        until(
            &format!("{times} nudges to reach the agent"),
            || self.nudges_heard().len() >= times,
            (),
        );
    }

    fn withheld(&mut self) -> proto::NudgeWithheld {
        self.record().compaction.unwrap_or_default().nudge_withheld()
    }

    /// Waits until the compaction plugin has judged everything reported so far, so that what it
    /// did not ask for is known not to come: it decides on its own thread, after the report
    /// has been answered.
    fn settled(&mut self) {
        plugins_settled(&mut self.control, "compaction");
    }

    fn queued(&mut self) -> bool {
        self.record().pending.contains(&i32::from(proto::PanePending::Compaction))
    }

    /// How full the agent says its context is, as `claude`'s statusline would.
    fn reports(&mut self, context_used: f32) {
        let report = proto::pane_request::Report {
            pane: "p1".to_string(),
            harness: "claude".to_string(),
            context_used: Some(context_used),
            ..Default::default()
        };
        let asked = self.control.ask(pane(proto::pane_request::Request::Report(report)));
        assert!(
            matches!(asked.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo),
            "the report was refused: {}",
            asked.answer.reason
        );
    }

    /// Reports `state` as `claude`'s hooks do, with `waiting` as the prompt hook sends one.
    fn hook_reports(&mut self, state: proto::AgentState, waiting: Option<&str>) {
        let mut report = proto::pane_request::Report {
            pane: "p1".to_string(),
            harness: "claude".to_string(),
            waiting: waiting.map(str::to_string),
            ..Default::default()
        };
        report.set_state(state);
        expect(
            &mut self.control,
            pane(proto::pane_request::Request::Report(report)),
            proto::Outcome::Done,
        );
    }

    /// Has the agent do a turn of somebody's work and finish it while nobody looks.
    fn finishes_unseen(&mut self) {
        use proto::AgentState::{Idle, Working};
        self.daemon.advance(QUIET);
        self.daemon.type_into("p1", "some work of mine");
        self.hook_reports(Working, Some(""));
        self.daemon.until_agent("p1", Working);
        self.hook_reports(Idle, None);
        self.daemon.until_agent("p1", Idle);
        assert_eq!(self.record().shown_state(), proto::PaneState::Done);
    }

    /// Reports that `claude` is compacting its context by itself, as its hooks do.
    fn reports_compacting(&mut self) {
        let compacting = proto::pane_request::Report {
            pane: "p1".to_string(),
            harness: "claude".to_string(),
            compacting: true,
            ..Default::default()
        };
        let compacting = pane(proto::pane_request::Request::Report(compacting));
        expect(&mut self.control, compacting, proto::Outcome::Done);
    }

    /// Declares a wait, as the agent does before ending its turn to wait on its own work.
    fn declares(&mut self, waiting: &str) {
        let report = proto::pane_request::Report {
            pane: "p1".to_string(),
            waiting: Some(waiting.to_string()),
            ..Default::default()
        };
        expect(
            &mut self.control,
            pane(proto::pane_request::Request::Report(report)),
            proto::Outcome::Done,
        );
    }

    fn waiting_on(&mut self) -> Option<String> {
        let records = snapshot(&mut self.control).panes;
        let record = records.into_iter().find(|record| record.pane == "p1")?;
        record.facts.and_then(|facts| facts.waiting)
    }

    /// Has the daemon load its manifests again, as an app connecting does.
    fn send_manifests(&mut self) {
        let send = session(proto::session_request::Request::SendManifests(
            proto::SendManifests::default(),
        ));
        let asked = self.control.ask(send);
        assert!(
            matches!(asked.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo),
            "sending the manifests was refused: {}",
            asked.answer.reason
        );
    }

    /// Waits until `p1`'s record says whether its agent compacts, with the agent still claude.
    fn until_record_compacts(&mut self, compacts: bool) {
        let control = &mut self.control;
        until_some(&format!("p1's record to say its agent compacts: {compacts}"), || {
            let record = snapshot(control).panes.into_iter().find(|record| record.pane == "p1")?;
            (record.harness.as_deref() == Some("claude") && record.agent_compacts == compacts)
                .then_some(())
        });
    }

    fn heard_file(&self) -> PathBuf {
        self.daemon.root().join("home/fake-agent-heard")
    }

    /// The compactions the agent has read.
    fn compactions_heard(&self) -> Vec<String> {
        std::fs::read_to_string(self.heard_file())
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with("/compact"))
            .map(str::to_string)
            .collect()
    }

    /// Every line the agent has read, in order.
    fn heard(&self) -> Vec<String> {
        std::fs::read_to_string(self.heard_file())
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn until_heard_line(&self, line: &str) {
        until_some(&format!("the agent to read {line:?}"), || {
            self.heard().iter().any(|heard| heard == line).then_some(())
        });
    }

    /// Posts `body` to `p1` from a peer, to be rung once its agent is idle, or `urgent`ly.
    fn post(&mut self, body: &str, urgent: bool) {
        use proto::msg_request::{Caller, Post, Request};
        let post = Post {
            body: body.to_string(),
            to: vec!["p1".to_string()],
            delivery: if urgent { proto::Delivery::Now } else { proto::Delivery::WhenIdle }.into(),
            ..Default::default()
        };
        let caller = Caller { as_name: Some("peer".to_string()), ..Caller::default() };
        let service = proto::request::Service::Msg(proto::MsgRequest {
            caller: Some(caller),
            request: Some(Request::Post(post)),
        });
        expect(&mut self.control, service, proto::Outcome::Done);
    }

    /// Waits until `p1`'s record says what it has queued to type at its agent's prompt.
    fn until_pending(&mut self, pending: &[proto::PanePending]) {
        let control = &mut self.control;
        let expected: Vec<i32> = pending.iter().copied().map(i32::from).collect();
        until_some(&format!("p1's record to say {pending:?}"), || {
            let record = snapshot(control).panes.into_iter().find(|record| record.pane == "p1")?;
            (record.pending == expected).then_some(())
        });
    }

    fn until_heard(&self, count: usize) {
        until_some(&format!("the agent to read {count} compactions"), || {
            (self.compactions_heard().len() >= count).then_some(())
        });
    }
}

#[test]
fn a_compaction_asked_of_an_agent_at_work_is_typed_once_it_is_idle() {
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    assert_eq!(p1.compact(Some(" keep the parser notes ")), proto::Outcome::Done);
    let at_work = p1.would_have_typed();
    assert_eq!(p1.typed(at_work), 0, "typed into an agent at work");

    p1.daemon.set_agent_state("p1", proto::AgentState::Idle);
    p1.daemon.advance(QUIET);
    p1.until_heard(1);
    p1.until_painted();
    let idle = p1.would_have_typed();
    assert_eq!(p1.typed(idle), 1, "typed once");
    assert_eq!(
        agent_heard_to_here(&p1.daemon, "p1"),
        ["working", "idle", "/compact keep the parser notes"]
    );
}

#[test]
fn a_compaction_is_refused_where_nothing_could_type_it() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut shell = Pane { daemon, control };
    assert_eq!(shell.compact(None), proto::Outcome::Refused, "a shell has no context");

    let mut p1 = Pane::with_an_agent();
    assert_eq!(p1.compact(Some("keep\nthe notes")), proto::Outcome::Refused, "two lines");
    assert_eq!(
        p1.compact(Some(&"x".repeat(COMPACT_TEXT_BYTES + 1))),
        proto::Outcome::Refused,
        "a brief over 64 KiB"
    );
    let elsewhere = proto::pane_request::Compact {
        pane: "p9".to_string(),
        focus: None,
        then: None,
        guards: None,
    };
    let asked = p1.control.ask(pane(proto::pane_request::Request::Compact(elsewhere)));
    assert_eq!(asked.outcome(), proto::Outcome::NotThere);
    let refused = p1.would_have_typed();
    assert_eq!(p1.typed(refused), 0);
    assert_eq!(agent_heard_to_here(&p1.daemon, "p1"), Vec::<String>::new());
}

/// A threshold set to `percent`, as a place that sets one says it.
#[expect(clippy::unnecessary_wraps, reason = "reads as the field it fills, which is optional")]
fn at(percent: u32) -> Option<Json> {
    Some(json!(percent))
}

/// A threshold turned off, which is not one left unset.
#[expect(clippy::unnecessary_wraps, reason = "reads as the field it fills, which is optional")]
fn off() -> Option<Json> {
    Some(json!("none"))
}

/// The thresholds one place sets, as the `compaction` plugin's table there.
#[expect(clippy::unnecessary_wraps, reason = "reads as the field it fills, which is optional")]
fn thresholds(compact_at: Option<Json>, nudge_at: Option<Json>) -> Option<Map<String, Json>> {
    Some(
        [("compact_at", compact_at), ("nudge_at", nudge_at)]
            .into_iter()
            .filter_map(|(key, value)| Some((key.to_string(), value?)))
            .collect(),
    )
}

/// The `compaction` plugin's settings wherever `config.toml` can set them.
#[derive(Clone, Default)]
struct Rules {
    root: Option<Map<String, Json>>,
    harnesses: Vec<Harness>,
    directories: Vec<Directory>,
}

#[derive(Clone)]
struct Harness {
    name: String,
    thresholds: Option<Map<String, Json>>,
}

#[derive(Clone)]
struct Directory {
    path: String,
    thresholds: Option<Map<String, Json>>,
}

/// The most specific place that sets a threshold decides it: the pane, then the directory it is
/// in, then its harness, then the root. Read off the pane's record, with the agent at work so
/// that a compaction queued stays queued.
#[test]
fn a_pane_is_compacted_at_the_most_specific_threshold_set_for_it() {
    use proto::ThresholdSource as Source;
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    let unset = (None, Source::Unset);
    let root = thresholds(at(85), None);
    let claude_exempt = Harness { name: "claude".to_string(), thresholds: thresholds(off(), None) };

    p1.rules(Rules { root: root.clone(), ..Default::default() });
    assert_eq!(p1.applied(), [(Some(85), Source::Root), unset]);

    p1.rules(Rules {
        root: root.clone(),
        harnesses: vec![claude_exempt.clone()],
        ..Default::default()
    });
    assert_eq!(
        p1.applied(),
        [(None, Source::Harness), unset],
        "\"none\" for claude beats the root"
    );
    p1.reports(99.0);
    p1.settled();
    assert!(!p1.queued(), "claude is exempt");

    let here = p1.record().directory;
    let around = std::path::Path::new(&here).parent().unwrap().display().to_string();
    let directories = vec![
        Directory { path: around, thresholds: thresholds(at(90), None) },
        Directory { path: here, thresholds: thresholds(at(50), None) },
    ];
    p1.rules(Rules { root, harnesses: vec![claude_exempt], directories });
    assert_eq!(p1.applied(), [(Some(50), Source::Directory), unset], "the longest directory");
    p1.reports(60.0);
    p1.until_pending(&[proto::PanePending::Compaction]);

    p1.own(off(), None);
    assert_eq!(p1.applied(), [(None, Source::Pane), unset]);
    // The plugin takes back what the threshold queued once it hears the threshold went.
    p1.until_pending(&[]);

    p1.own(at(70), None);
    p1.reports(60.0);
    p1.settled();
    assert!(!p1.queued(), "60 is under the pane's own 70");
    p1.reports(75.0);
    p1.until_pending(&[proto::PanePending::Compaction]);

    let clear = proto::pane_request::SetPluginSettings {
        pane: "p1".to_string(),
        plugin: "compaction".to_string(),
        unset: vec!["compact_at".to_string(), "nudge_at".to_string()],
        ..Default::default()
    };
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::SetPluginSettings(clear)),
        proto::Outcome::Done,
    );
    assert_eq!(p1.applied(), [(Some(50), Source::Directory), unset], "the rules decide again");
    assert_eq!(p1.own_thresholds(), None);
}

/// A threshold in tokens is published beside the percent and compacts once a report's count of
/// tokens reaches it, whatever the percent says.
#[test]
fn a_pane_is_compacted_at_a_count_of_tokens() {
    use proto::ThresholdSource as Source;
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    let mut root = thresholds(at(85), None).unwrap();
    root.insert("compact_at_tokens".to_string(), json!(400_000));
    p1.rules(Rules { root: Some(root), ..Default::default() });
    let applied = p1.record().compaction.expect("the daemon says what applies");
    let tokens = applied.compact_at_tokens.unwrap_or_default();
    assert_eq!((tokens.tokens, tokens.source()), (Some(400_000), Source::Root));
    assert_eq!(applied.nudge_at_tokens.unwrap_or_default().source(), Source::Unset);

    let counted = |tokens| proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        context_tokens_update: Some(
            proto::pane_request::report::ContextTokensUpdate::ContextTokens(tokens),
        ),
        context_window_tokens: Some(1_000_000),
        context_used: Some(f32::from(u16::try_from(tokens / 10_000).unwrap())),
        ..Default::default()
    };
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Report(counted(390_000))),
        proto::Outcome::Done,
    );
    p1.settled();
    assert!(!p1.queued(), "under both thresholds");
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Report(counted(410_000))),
        proto::Outcome::Done,
    );
    p1.until_pending(&[proto::PanePending::Compaction]);
}

/// A pane's own thresholds last as long as the pane does: a daemon that restarted, one that took
/// the pane over, and a reopening all bring them back.
#[test]
fn a_panes_own_thresholds_survive_a_restart_a_handoff_and_a_reopen() {
    use crate::persistence::{stop, until_restored, until_saved};
    use proto::ThresholdSource as Source;
    let mut p1 = Pane::with_an_agent();
    make(&mut p1.control, create("p2", beside("p1", proto::Side::Down)));
    p1.own(off(), at(70));
    let own = Some(json!({ "compact_at": "none", "nudge_at": 70 }));
    until_saved(&p1.daemon, "nudge_at");

    stop(&mut p1.daemon, &mut p1.control);
    p1.daemon.restart();
    p1.control = p1.daemon.connect();
    until_restored(&mut p1.control, 2);
    assert_eq!(p1.own_thresholds(), own, "restarted");
    assert_eq!(p1.applied(), [(None, Source::Pane), (Some(70), Source::Pane)], "and applied");

    let answer = p1.daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    p1.control = p1.daemon.connect();
    assert_eq!(p1.own_thresholds(), own, "handed over");

    crate::reopen::close(&mut p1.control, "p1");
    crate::reopen::reopened(&mut p1.control, "p1", "t9");
    assert_eq!(p1.own_thresholds(), own, "reopened");
}

/// Past `nudge_at` the agent is posted a message from `@zeno`, once each time its context
/// crosses the line.
#[test]
fn past_nudge_at_an_agent_is_told_to_compact_itself_once_per_crossing() {
    let mut p1 = Pane::with_an_agent();
    p1.rules(Rules { root: thresholds(at(85), at(60)), ..Default::default() });
    p1.reports(50.0);
    p1.reports(62.0);
    p1.until_nudged(1);
    p1.until_painted();
    p1.reports(70.0);
    let past = p1.daemon.advance(NUDGE_RETRIED);
    let nudges = p1.nudges_posted();
    if nudges != 1 {
        let log = std::fs::read_to_string(p1.daemon.root().join("daemon.log")).unwrap_or_default();
        panic!("nudged {nudges} times while still past it: {:#?}\n{log}", p1.record());
    }
    assert_eq!(p1.typed(past), 0, "70 is under compact_at");

    p1.reports(30.0);
    p1.reports(61.0);
    p1.until_nudged(2);
    assert_eq!(agent_heard_to_here(&p1.daemon, "p1"), p1.nudges_heard());
}

/// A daemon that takes a pane over knows its agent was nudged, as the agent, still running in the
/// same context, does: the compaction plugin's store crosses the handoff.
#[test]
fn a_nudged_agent_is_not_nudged_again_after_a_handoff() {
    let mut p1 = Pane::with_an_agent();
    p1.rules(Rules { root: thresholds(at(85), at(60)), ..Default::default() });

    // Use the pane's hook so the report comes from the right process group even when an outer
    // agent runs the test. Check the nested report before handoff, while the group is known.
    let report = |daemon: &Daemon, line: &str, count, expected| {
        daemon.type_into("p1", line);
        assert_eq!(crate::attribution::until_reported(daemon, count)[count - 1], expected);
    };
    report(&p1.daemon, "hook --context-used 62", 1, "hook 0");
    report(&p1.daemon, "nested --agent claude --context-used 30", 2, "nested 1");
    assert_eq!(p1.record().facts.unwrap().context_used, Some(62.0));
    p1.until_painted();
    p1.daemon.advance(QUIET);
    p1.until_nudged(1);
    p1.until_painted();

    let answer = p1.daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    p1.control = p1.daemon.connect();

    report(&p1.daemon, "hook --context-used 63", 3, "hook 0");
    assert_eq!(p1.record().facts.unwrap().context_used, Some(63.0));
    p1.settled();
    p1.daemon.advance(NUDGE_RETRIED);
    assert_eq!(p1.nudges_posted(), 1, "nudged again after the handoff");

    report(&p1.daemon, "hook --context-used 30", 4, "hook 0");
    p1.settled();
    report(&p1.daemon, "hook --context-used 64", 5, "hook 0");
    p1.until_posted(2);
}

/// A handoff cannot capture a pane between a nudge's post and the writing down of how it ended:
/// its freeze waits for the ending, and while that is held it gives up and is refused. The daemon
/// that keeps the pane then finishes the nudge's bookkeeping and does not post it again.
/// `a_nudged_agent_is_not_nudged_again_after_a_handoff` covers a handoff once the ending is
/// written.
#[test]
fn a_handoff_cannot_land_between_a_nudge_and_its_bookkeeping() {
    let daemon = Daemon::start_held_with(&[
        ("ZENO_DAEMON_VERBS_FAULT", "hold-at:ended"),
        ("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-freeze"),
    ]);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let mut p1 = Pane { daemon, control };
    p1.rules(Rules { root: thresholds(at(85), at(60)), ..Default::default() });
    p1.settled();

    let journals = p1.daemon.socket_path().with_extension("verbs");
    std::fs::create_dir_all(&journals).unwrap();
    let hold = journals.join("acting.hold");
    std::fs::write(&hold, "").unwrap();
    p1.reports(62.0);
    until_some("the nudge's ending to reach the hold", || {
        (std::fs::read_to_string(&hold).ok()? == "held").then_some(())
    });
    assert_eq!(p1.nudges_posted(), 1, "the nudge is posted before its ending is written");

    // Paused before the freeze, so the freeze starts with the ending held and waits on it.
    let replacing = p1.daemon.start_replacing(None);
    p1.daemon.paused();
    p1.daemon.resume();
    // Let go once the handoff has given up: putting the daemon back as it was writes the
    // journals again, and waits for the held write to do it.
    let log = p1.daemon.root().join("daemon.log");
    until_some("the handoff to give up", || {
        std::fs::read_to_string(&log).ok()?.contains("daemon.handoff.failed").then_some(())
    });
    std::fs::remove_file(&hold).unwrap();
    let refused = p1.daemon.finish_replacing(replacing);
    assert_ne!(refused.outcome(), proto::Outcome::Done, "handed over mid-nudge");
    assert!(
        refused.reason.contains("a verb being carried out did not finish"),
        "{}",
        refused.reason
    );

    p1.settled();
    p1.daemon.advance(NUDGE_RETRIED);
    p1.settled();
    assert_eq!(p1.nudges_posted(), 1, "nudged again after the handoff was refused");
}

/// After a restart the agent that comes back starts a context nothing has judged, so one past
/// `nudge_at` is told again.
#[test]
fn an_agent_nudged_before_a_restart_is_nudged_again_after_it() {
    use crate::persistence::{stop, until_restored};
    let mut p1 = Pane::with_an_agent();
    p1.rules(Rules { root: thresholds(at(85), at(60)), ..Default::default() });
    p1.reports(62.0);
    p1.until_posted(1);
    p1.settled();

    stop(&mut p1.daemon, &mut p1.control);
    p1.daemon.restart();
    p1.control = p1.daemon.connect();
    until_restored(&mut p1.control, 1);
    p1.daemon.run_agent("p1");
    p1.reports(63.0);
    p1.until_posted(2);
}

/// A clear somebody asks for replaces a compaction the plugin queued and nobody typed yet, and the
/// plugin, told its compaction was superseded, does not ask again.
#[test]
fn a_persons_clear_outranks_a_threshold_compaction_not_yet_typed() {
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    p1.compact_at(Some(50.0));
    p1.reports(60.0);
    p1.until_pending(&[proto::PanePending::Compaction]);

    assert_eq!(p1.clear_then(None), proto::Outcome::Done);
    p1.daemon.set_agent_state("p1", proto::AgentState::Idle);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("/clear");
    p1.until_painted();
    let cleared = p1.would_have_typed();
    assert_eq!(p1.typed(cleared), 1, "the clear and nothing else");
    assert_eq!(agent_heard_to_here(&p1.daemon, "p1"), ["working", "idle", "/clear"]);
}

/// An agent that passes both thresholds in one turn is compacted and not also told to compact
/// itself.
#[test]
fn an_agent_about_to_be_compacted_is_not_nudged() {
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    p1.rules(Rules { root: thresholds(at(85), at(60)), ..Default::default() });
    p1.reports(90.0);
    p1.until_pending(&[proto::PanePending::Compaction]);
    p1.daemon.set_agent_state("p1", proto::AgentState::Idle);
    p1.daemon.advance(QUIET);
    p1.until_heard(1);
    p1.until_painted();
    p1.daemon.advance(NUDGE_RETRIED);
    assert_eq!(p1.nudges_posted(), 0);
    assert_eq!(agent_heard_to_here(&p1.daemon, "p1"), ["working", "idle", "/compact"]);
}

/// A nudge that could do no good is not sent, and the pane's record says why: one at or above
/// the percent the pane is compacted at, and one for an agent whose harness gives no way to
/// compact it, as Codex's does not.
#[test]
fn a_nudge_that_would_do_no_good_is_withheld_and_the_record_says_why() {
    let mut p1 = Pane::with_an_agent();
    p1.rules(Rules { root: thresholds(at(85), at(60)), ..Default::default() });
    assert_eq!(p1.withheld(), proto::NudgeWithheld::None);

    p1.own(None, at(85));
    assert_eq!(p1.withheld(), proto::NudgeWithheld::AtOrAboveCompactAt);
    p1.reports(84.0);

    let override_file = p1.daemon.root().join("home/.zeno/agent-detection/claude.toml");
    let without: String = std::fs::read_to_string(&override_file)
        .expect("the harness wrote it")
        .lines()
        .filter(|line| !line.trim_start().starts_with("compact"))
        .flat_map(|line| [line, "\n"])
        .collect();
    std::fs::write(&override_file, &without).expect("the override is rewritten");
    p1.send_manifests();
    p1.until_record_compacts(false);
    // Read afresh, so left unjudged a while, as a new agent is.
    p1.daemon.advance(STARTUP_GRACE);
    p1.daemon.until_agent("p1", proto::AgentState::Idle);
    // Lowered only now: the compaction plugin judges a pane again when its thresholds change, so
    // a nudge_at lowered under the 84% already reported, while the harness could still compact,
    // would be a nudge that does good, told at once.
    p1.own(None, at(60));
    assert_eq!(p1.withheld(), proto::NudgeWithheld::HarnessCannotCompact);
    p1.reports(84.5);

    p1.daemon.advance(NUDGE_RETRIED);
    assert_eq!(p1.nudges_posted(), 0);
    assert_eq!(agent_heard_to_here(&p1.daemon, "p1"), Vec::<String>::new());
}

/// A compaction somebody asked for is theirs: no change of threshold takes it back.
#[test]
fn a_change_of_threshold_leaves_a_compaction_somebody_asked_for() {
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    p1.compact_at(Some(50.0));
    p1.reports(60.0);
    p1.until_pending(&[proto::PanePending::Compaction]);
    assert_eq!(p1.compact(Some("the plan")), proto::Outcome::Done);
    p1.own(off(), None);
    // The plugin takes back only its own compaction, and does so on its own thread.
    p1.settled();
    assert!(p1.queued());
}

/// A pane's own threshold is checked against the `compaction` plugin before it is kept, so one
/// no context can reach is refused.
#[test]
fn a_panes_own_threshold_that_is_no_percent_is_refused() {
    let mut p1 = Pane::with_an_agent();
    let set = proto::pane_request::SetPluginSettings {
        pane: "p1".to_string(),
        plugin: "compaction".to_string(),
        set_json: [("nudge_at".to_string(), "101".to_string())].into(),
        unset: Vec::new(),
    };
    let refused = p1.control.ask(pane(proto::pane_request::Request::SetPluginSettings(set)));
    assert_eq!(refused.outcome(), proto::Outcome::Refused, "101 is no percent of a context");
    assert_eq!(p1.own_thresholds(), None);
}

#[test]
fn past_compact_at_an_agent_is_compacted_once_per_crossing() {
    let mut p1 = Pane::with_an_agent();
    p1.reports(99.0);
    let unset = p1.would_have_typed();
    assert_eq!(p1.typed(unset), 0, "compacted with compact_at unset");

    p1.compact_at(Some(80.0));
    p1.reports(85.0);
    p1.until_heard(1);
    p1.until_painted();
    p1.daemon.advance(SETTLE);
    p1.reports(86.0);
    p1.reports(90.0);
    let past = p1.would_have_typed();
    assert_eq!(p1.typed(past), 1, "compacted again while still past it");

    p1.reports(30.0);
    p1.reports(82.0);
    p1.until_heard(2);
    assert_eq!(agent_heard_to_here(&p1.daemon, "p1"), ["/compact", "/compact"]);
}

#[test]
fn a_threshold_compaction_is_done_when_its_start_is_reported_before_it_is_seen_taken() {
    let mut p1 = Pane::with_an_agent();
    p1.compact_at(Some(80.0));
    p1.reports(85.0);
    p1.until_heard_line("/compact");
    p1.until_painted();

    p1.reports_compacting();
    assert!(p1.record().compacting_itself);
    p1.settled();
    let before = p1.daemon.settle();
    assert_eq!(p1.typed(before), 1);
    assert_eq!(following(&p1.daemon).count_logged(before, &["daemon.compact.taken"]), 0);
    let journal = p1.daemon.socket_path().with_extension("verbs").join("asked.log");
    let asked = std::fs::read_to_string(journal).unwrap();
    assert!(asked.lines().any(|line| {
        line.contains(r#""operation":"threshold:p1:"#)
            && line.contains(r#""standing":"cancel_wanted""#)
    }));

    p1.daemon.advance(SETTLE);
    p1.settled();
    p1.daemon.settle();
    let records = logged_by(&p1.daemon, None);
    let made = records
        .iter()
        .find(|record| {
            record["event"] == "plugin.intent"
                && record["plugin"] == "compaction"
                && record["intent"] == "compact"
                && !record["submission"].is_null()
        })
        .map(submission)
        .expect("the compaction plugin submitted a threshold operation");
    let outcomes: Vec<_> = records
        .iter()
        .filter(|record| record["event"] == "verb.ended" && submission(record) == made)
        .map(|record| &record["outcome"])
        .collect();
    assert_eq!(outcomes, [&json!("done")]);
    assert_eq!(
        records.iter().filter(|record| record["event"] == "plugin.compaction.compacted").count(),
        1,
    );
    assert_eq!(p1.compactions_heard(), ["/compact"]);
}

/// A pane wanting a rename and a compaction gets both, the rename first, and neither is given up
/// for the other sitting in its prompt.
#[test]
fn a_rename_and_a_compaction_are_both_typed_in_turn() {
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    let rename =
        proto::pane_request::Rename { pane: "p1".to_string(), name: Some("builder".to_string()) };
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Rename(rename)),
        proto::Outcome::Done,
    );
    assert_eq!(p1.compact(None), proto::Outcome::Done);
    p1.daemon.set_agent_state("p1", proto::AgentState::Idle);

    p1.daemon.advance(QUIET);
    p1.until_heard_line("/rename builder");
    p1.until_painted();
    // Let the first check run late enough that the rename could be typed again from the
    // snapshot it took before seeing the rename complete.
    let late = p1.daemon.advance(QUIET);
    assert_eq!(following(&p1.daemon).count_logged(late, &["session.name.typed"]), 1);
    p1.until_heard(1);
    p1.until_painted();
    p1.would_have_typed();
    assert_eq!(
        agent_heard_to_here(&p1.daemon, "p1"),
        ["working", "idle", "/rename builder", "/compact"]
    );
}

#[test]
fn crossing_again_while_a_compaction_is_queued_types_one_compaction() {
    let submissions = |records: &[Json]| {
        records
            .iter()
            .filter(|record| {
                record["event"] == "plugin.intent"
                    && record["plugin"] == "compaction"
                    && record["intent"] == "compact"
                    && !record["submission"].is_null()
            })
            .map(submission)
            .collect::<Vec<_>>()
    };
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    p1.compact_at(Some(80.0));
    p1.reports(90.0);
    p1.until_pending(&[proto::PanePending::Compaction]);
    let first = until_some("the queued threshold compaction's submission", || {
        submissions(&logged_by(&p1.daemon, None)).first().copied()
    });
    p1.reports(30.0);
    p1.reports(90.0);
    until_some("the first compaction to be cancelled and a new one to be submitted", || {
        let records = logged_by(&p1.daemon, None);
        let cancelled = records.iter().any(|record| {
            record["event"] == "verb.ended"
                && record["outcome"] == "cancelled"
                && submission(record) == first
        });
        (cancelled && submissions(&records).iter().any(|&id| id != first)).then_some(())
    });

    p1.daemon.set_agent_state("p1", proto::AgentState::Idle);
    p1.daemon.advance(QUIET);
    p1.until_heard(1);
    p1.until_painted();
    let idle = p1.would_have_typed();
    assert_eq!(p1.typed(idle), 1, "typed once");
    p1.until_pending(&[]);
    assert_eq!(p1.compactions_heard(), ["/compact"]);
}

#[test]
fn turning_compact_at_off_takes_back_its_compaction_not_yet_typed() {
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    p1.compact_at(Some(50.0));
    p1.reports(60.0);
    p1.until_pending(&[proto::PanePending::Compaction]);
    p1.compact_at(None);
    p1.daemon.set_agent_state("p1", proto::AgentState::Idle);
    let idle = p1.would_have_typed();
    assert_eq!(p1.typed(idle), 0);
    assert_eq!(agent_heard_to_here(&p1.daemon, "p1"), ["working", "idle"]);
}

/// A view offers compacting on the record's word rather than a manifest of its own, so the
/// record says it of the agent this daemon detected, and of nothing else.
#[test]
fn a_panes_record_says_whether_its_agent_compacts() {
    let mut p1 = Pane::with_an_agent();
    make(&mut p1.control, create("p2", in_new_tab("t2")));

    let records = snapshot(&mut p1.control).panes;
    let compacts = |name: &str| {
        records.iter().find(|record| record.pane == name).map(|record| record.agent_compacts)
    };
    assert_eq!(compacts("p1"), Some(true), "claude's manifest gives `/compact`");
    assert_eq!(compacts("p2"), Some(false), "a shell has no agent to compact");
    let clears = |name: &str| {
        records.iter().find(|record| record.pane == name).map(|record| record.agent_clears)
    };
    assert_eq!(clears("p1"), Some(true), "claude's manifest gives `/clear`");
    assert_eq!(clears("p2"), Some(false), "a shell has no agent to clear");
}

/// An override saved while an agent runs can give it a compact line or take one away, and
/// detection still finds the same agent, so nothing else would say it again. Sending the
/// manifests, which the app does on every connect, does.
#[test]
fn an_override_that_changes_the_compact_line_is_said_again() {
    let mut p1 = Pane::with_an_agent();
    let override_file = p1.daemon.root().join("home/.zeno/agent-detection/claude.toml");
    let with_compact = std::fs::read_to_string(&override_file).expect("the harness wrote it");
    let without: String = with_compact
        .lines()
        .filter(|line| !line.trim_start().starts_with("compact"))
        .flat_map(|line| [line, "\n"])
        .collect();
    assert_ne!(without, with_compact, "the harness's manifest gives a compact line to remove");

    std::fs::write(&override_file, &without).expect("the override is rewritten");
    p1.send_manifests();
    p1.until_record_compacts(false);

    std::fs::write(&override_file, &with_compact).expect("the override is restored");
    p1.send_manifests();
    p1.until_record_compacts(true);
}

/// A compaction asked to be followed by a prompt has it typed as the agent's next prompt, once the
/// compaction has run: not while the agent is still compacting, which reads as working. The record
/// says which of the two is queued all the while.
#[test]
fn a_compaction_with_a_prompt_has_it_typed_once_the_compaction_has_run() {
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    let asked = p1.compact_then(Some("keep the work notes"), Some("carry on with the plan"));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    p1.until_pending(&[proto::PanePending::Compaction]);

    p1.daemon.set_agent_state("p1", proto::AgentState::Idle);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("/compact keep the work notes");
    p1.daemon.until_agent("p1", proto::AgentState::Working);
    p1.daemon.advance(SETTLE);
    p1.until_pending(&[proto::PanePending::FollowUp]);
    let compacting = p1.would_have_typed();
    assert_eq!(p1.typed(compacting), 1, "typed while the compaction ran");

    p1.daemon.type_into("p1", "rest");
    p1.daemon.until_agent("p1", proto::AgentState::Idle);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("carry on with the plan");
    p1.until_painted();
    p1.daemon.advance(SETTLE);
    p1.until_pending(&[]);
    assert_eq!(
        agent_heard_to_here(&p1.daemon, "p1"),
        ["working", "idle", "/compact keep the work notes", "rest", "carry on with the plan"]
    );
}

/// A message posted while a compaction runs waits for the prompt the compaction was asked to be
/// followed by: that prompt is the agent carrying on with its work, and it was asked for first. An
/// urgent post, which may otherwise be typed into an agent at work, waits too, rather than be
/// queued into the compaction's turn and sent ahead of the prompt as that turn ends.
#[test]
fn a_message_posted_during_a_compaction_waits_for_its_prompt() {
    for urgent in [false, true] {
        let mut p1 = Pane::with_an_agent();
        p1.daemon.set_agent_state("p1", proto::AgentState::Working);
        let asked = p1.compact_then(Some("keep the work notes"), Some("carry on with the plan"));
        assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
        p1.daemon.set_agent_state("p1", proto::AgentState::Idle);
        p1.daemon.advance(QUIET);
        p1.until_heard_line("/compact keep the work notes");
        p1.daemon.until_agent("p1", proto::AgentState::Working);
        p1.daemon.advance(SETTLE);
        p1.until_pending(&[proto::PanePending::FollowUp]);

        p1.post("a peer's news", urgent);
        p1.would_have_typed();
        p1.daemon.type_into("p1", "rest");
        p1.daemon.until_agent("p1", proto::AgentState::Idle);
        p1.daemon.advance(QUIET);
        p1.until_heard_line("carry on with the plan");
        p1.until_painted();
        p1.daemon.advance(SETTLE);
        p1.until_pending(&[]);
        p1.would_have_typed();
        p1.would_have_typed();
        let heard = agent_heard_to_here(&p1.daemon, "p1");
        let prompt = heard.iter().position(|line| line == "carry on with the plan");
        let wake = heard.iter().position(|line| line.starts_with("[zeno] "));
        assert!(prompt.is_some() && wake.is_some(), "urgent {urgent}: {heard:?}");
        assert!(prompt < wake, "urgent {urgent}: the message came first: {heard:?}");
    }
}

/// An agent that reports its own state reads idle for a moment after its screen has gone to work
/// on the compaction, since its last idle report outranks the screen until the screen has said
/// otherwise for a while. The compaction is taken all the same, and its prompt follows it.
#[test]
fn a_compaction_taken_while_the_agents_idle_report_still_stands_has_its_prompt_typed() {
    let mut p1 = Pane::with_an_agent();
    p1.daemon.type_into("p1", "hook --agent claude --state idle");
    let reported = p1.daemon.root().join("home/fake-agent-reported");
    until_some("the agent's idle report to be taken", || {
        std::fs::read_to_string(&reported).ok().filter(|said| said.contains("hook 0"))
    });
    p1.until_painted();
    let asked = p1.compact_then(Some("keep the work notes"), Some("carry on with the plan"));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);

    p1.daemon.advance(QUIET);
    p1.until_heard_line("/compact keep the work notes");
    until_text(&mut p1.control, "p1", "PROBE-STATE:WORKING");
    p1.daemon.advance(SETTLE);
    p1.until_pending(&[proto::PanePending::FollowUp]);
    p1.daemon.type_into("p1", "rest");
    until_text(&mut p1.control, "p1", "PROBE-STATE:IDLE");
    p1.daemon.advance(QUIET);
    p1.until_heard_line("carry on with the plan");
}

/// A wait the agent declared outlasts a compaction typed while it waits: the adapter's prompt
/// hook reports the compaction's turn with no wait, as it reports a person's prompt, and the turn
/// ends without the agent saying the wait again. A person's prompt still ends it.
#[test]
fn a_declared_wait_outlasts_a_compaction_typed_while_it_waits() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    p1.hook_reports(Working, None);
    p1.declares("the full gate");
    p1.hook_reports(Idle, None);
    assert_eq!(p1.waiting_on().as_deref(), Some("the full gate"));

    assert_eq!(p1.compact(Some("keep the work notes")), proto::Outcome::Done);
    p1.until_heard_line("/compact keep the work notes");
    p1.hook_reports(Working, Some(""));
    p1.hook_reports(Idle, None);
    assert_eq!(p1.waiting_on().as_deref(), Some("the full gate"), "the compaction ended it");

    p1.daemon.type_into("p1", "rest");
    p1.until_heard_line("rest");
    p1.hook_reports(Working, Some(""));
    assert_eq!(p1.waiting_on(), None, "a person's prompt");
}

/// The same with no hooks, where the turn's start read off the screen is all that says a prompt
/// came; a turn somebody starts still ends the wait.
#[test]
fn a_declared_wait_outlasts_a_compaction_typed_into_an_agent_with_no_hooks() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", Working);
    p1.declares("the full gate");
    p1.daemon.set_agent_state("p1", Idle);

    assert_eq!(p1.compact(Some("keep the work notes")), proto::Outcome::Done);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("/compact keep the work notes");
    p1.daemon.until_agent("p1", Working);
    p1.daemon.type_into("p1", "rest");
    p1.daemon.until_agent("p1", Idle);
    assert_eq!(p1.waiting_on().as_deref(), Some("the full gate"), "the compaction ended it");

    p1.daemon.set_agent_state("p1", Working);
    p1.daemon.set_agent_state("p1", Idle);
    assert_eq!(p1.waiting_on(), None, "a turn somebody started");
}

/// A compaction is not work the agent finished, so it leaves the pane as it was: idle once seen,
/// and done if the agent finished something first. Work in the same turn still finishes.
#[test]
fn a_compaction_leaves_a_pane_idle_or_done_as_it_was() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    let compacts = |p1: &mut Pane, focus: &str, meanwhile: Option<&str>| {
        assert_eq!(p1.compact(Some(focus)), proto::Outcome::Done);
        p1.daemon.advance(QUIET);
        p1.until_heard_line(&format!("/compact {focus}"));
        p1.hook_reports(Working, Some(""));
        p1.daemon.until_agent("p1", Working);
        if let Some(line) = meanwhile {
            p1.daemon.advance(SETTLE);
            p1.daemon.type_into("p1", line);
            p1.until_heard_line(line);
        }
        p1.hook_reports(Idle, None);
        p1.daemon.until_agent("p1", Idle);
        p1.daemon.advance(SETTLE);
        p1.until_pending(&[]);
        p1.record().shown_state()
    };
    assert_eq!(compacts(&mut p1, "one", None), proto::PaneState::Idle, "nothing had finished");

    p1.daemon.advance(QUIET);
    p1.daemon.type_into("p1", "some work of mine");
    p1.hook_reports(Working, Some(""));
    p1.daemon.until_agent("p1", Working);
    p1.hook_reports(Idle, None);
    p1.daemon.until_agent("p1", Idle);
    assert_eq!(p1.record().shown_state(), proto::PaneState::Done);
    assert_eq!(compacts(&mut p1, "two", None), proto::PaneState::Done, "still not seen");

    let seen = proto::pane_request::Seen { panes: vec!["p1".to_string()] };
    expect(&mut p1.control, pane(proto::pane_request::Request::Seen(seen)), proto::Outcome::Done);
    assert_eq!(compacts(&mut p1, "three", None), proto::PaneState::Idle, "seen");
    let worked = compacts(&mut p1, "four", Some("and fix the tests"));
    assert_eq!(worked, proto::PaneState::Done, "somebody's work in the same turn");
}

/// A finish nobody has seen stands through a compaction rather than going and coming back, which
/// a window would raise as a second finish. So a look during the compaction is a look at it: the
/// pane ends idle, where a pane nobody looked at ends done.
#[test]
fn a_finish_nobody_has_seen_stands_through_a_compaction() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    let compacts = |p1: &mut Pane, focus: &str, looked: bool| {
        assert_eq!(p1.compact(Some(focus)), proto::Outcome::Done);
        p1.daemon.advance(QUIET);
        p1.until_heard_line(&format!("/compact {focus}"));
        p1.hook_reports(Working, Some(""));
        p1.daemon.until_agent("p1", Working);
        assert!(p1.record().finished_unseen, "the finish went while compacting {focus}");
        if looked {
            let seen = proto::pane_request::Seen { panes: vec!["p1".to_string()] };
            let seen = pane(proto::pane_request::Request::Seen(seen));
            expect(&mut p1.control, seen, proto::Outcome::Done);
            assert!(!p1.record().finished_unseen, "a look while compacting {focus}");
        }
        p1.hook_reports(Idle, None);
        p1.daemon.until_agent("p1", Idle);
        p1.daemon.advance(SETTLE);
        p1.until_pending(&[]);
        p1.record().shown_state()
    };
    p1.finishes_unseen();
    assert_eq!(compacts(&mut p1, "one", false), proto::PaneState::Done, "nobody looked");
    assert_eq!(compacts(&mut p1, "two", true), proto::PaneState::Idle, "looked at meanwhile");
}

/// A harness can say it is compacting by itself after the turn has begun, which read as new work
/// and cleared the finish; the finish comes back as soon as it says so.
#[test]
fn a_finish_comes_back_when_a_harness_says_its_turn_is_a_compaction() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    p1.finishes_unseen();

    // Long enough after the typing that this turn is not taken as what it started.
    p1.daemon.advance(Duration::from_secs(11));
    p1.hook_reports(Working, None);
    p1.daemon.until_agent("p1", Working);
    p1.reports_compacting();
    assert!(p1.record().finished_unseen, "the finish before the compaction");
    p1.hook_reports(Idle, None);
    p1.daemon.until_agent("p1", Idle);
    assert_eq!(p1.record().shown_state(), proto::PaneState::Done);
}

/// A harness saying late that its turn is a compaction brings back no finish while the agent waits
/// on its own work: the wait holds the finish back, and an off-screen pane would read done.
#[test]
fn a_late_compaction_report_brings_back_no_finish_while_a_wait_stands() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    p1.hook_reports(Working, None);
    p1.daemon.until_agent("p1", Working);
    p1.declares("the full gate");
    p1.hook_reports(Idle, None);
    p1.daemon.until_agent("p1", Idle);
    assert_eq!(p1.record().shown_state(), proto::PaneState::Waiting);

    p1.daemon.advance(Duration::from_secs(11));
    p1.hook_reports(Working, None);
    p1.daemon.until_agent("p1", Working);
    p1.reports_compacting();
    assert!(!p1.record().finished_unseen, "a finish beside the wait");
}

/// Somebody's prompt taken during a compaction makes the turn's end a new finish, so a window is
/// told the finish before it went, and asks again for this one.
#[test]
fn a_prompt_joining_a_compaction_ends_in_a_new_finish() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    p1.finishes_unseen();
    let mut watcher = p1.daemon.connect();
    expect(&mut watcher, subscribe_request(), proto::Outcome::Done);

    assert_eq!(p1.compact(Some("one")), proto::Outcome::Done);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("/compact one");
    p1.hook_reports(Working, Some(""));
    p1.daemon.until_agent("p1", Working);
    p1.daemon.advance(SETTLE);
    p1.daemon.type_into("p1", "and fix the tests");
    p1.until_heard_line("and fix the tests");
    p1.hook_reports(Idle, None);
    p1.daemon.until_agent("p1", Idle);
    assert_eq!(p1.record().shown_state(), proto::PaneState::Done);

    let p1_at_rest = |event: &proto::Event| match event.event.as_ref() {
        Some(proto::event::Event::PaneChanged(changed)) => changed
            .pane
            .as_ref()
            .filter(|pane| pane.pane == "p1" && pane.agent_state() == Idle)
            .map(|pane| pane.finished_unseen),
        _ => None,
    };
    events_until(&mut watcher, "the finish cleared and then set at the turn's end", |events| {
        let finishes: Vec<bool> = events.iter().filter_map(p1_at_rest).collect();
        finishes.windows(2).any(|pair| pair == [false, true])
    });
}

/// A daemon that takes a pane over during a compaction ends it with the finish the pane had.
#[test]
fn a_finish_survives_a_handoff_during_a_compaction() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    p1.finishes_unseen();
    assert_eq!(p1.compact(Some("one")), proto::Outcome::Done);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("/compact one");
    p1.hook_reports(Working, Some(""));
    p1.daemon.until_agent("p1", Working);

    let answer = p1.daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    p1.control = p1.daemon.connect();
    assert!(p1.record().finished_unseen, "handed over without its finish");
    p1.hook_reports(Idle, None);
    p1.daemon.until_agent("p1", Idle);
    assert_eq!(p1.record().shown_state(), proto::PaneState::Done);
}

/// A compaction that a wait ends during leaves the finish the wait held back to be seen.
#[test]
fn a_wait_that_ends_during_a_compaction_leaves_its_turn_finished() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    p1.hook_reports(Working, None);
    p1.daemon.until_agent("p1", Working);
    p1.declares("the full gate");
    p1.hook_reports(Idle, None);
    p1.daemon.until_agent("p1", Idle);
    assert_eq!(p1.record().shown_state(), proto::PaneState::Waiting);

    assert_eq!(p1.compact(Some("one")), proto::Outcome::Done);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("/compact one");
    p1.hook_reports(Working, Some(""));
    p1.daemon.until_agent("p1", Working);
    p1.declares("");
    p1.hook_reports(Idle, None);
    p1.daemon.until_agent("p1", Idle);
    assert_eq!(p1.record().shown_state(), proto::PaneState::Done);
}

/// A later ask is what its asker means: one with no prompt takes back a prompt still owed.
#[test]
fn a_later_compaction_takes_back_a_prompt_still_owed() {
    let mut p1 = Pane::with_an_agent();
    let asked = p1.compact_then(Some("work through it"), Some("carry on"));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    p1.until_heard_line("/compact work through it");
    p1.daemon.until_agent("p1", proto::AgentState::Working);
    p1.daemon.advance(SETTLE);
    p1.until_pending(&[proto::PanePending::FollowUp]);

    assert_eq!(p1.compact(Some("again")), proto::Outcome::Done);
    p1.until_pending(&[proto::PanePending::Compaction]);
    p1.daemon.type_into("p1", "rest");
    p1.daemon.until_agent("p1", proto::AgentState::Idle);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("/compact again");
    p1.until_painted();
    let compacted = p1.would_have_typed();
    assert_eq!(p1.typed(compacted), 2, "the two compactions and no prompt");
    p1.until_pending(&[]);
    assert_eq!(
        agent_heard_to_here(&p1.daemon, "p1"),
        ["/compact work through it", "rest", "/compact again"]
    );
}

#[test]
fn a_prompt_to_carry_on_with_refuses_an_oversized_prompt_or_control_character() {
    let mut p1 = Pane::with_an_agent();
    let refused = |p1: &mut Pane, then: &str| p1.compact_then(None, Some(then)).outcome();
    assert_eq!(refused(&mut p1, "two\0lines"), proto::Outcome::Refused);
    assert_eq!(refused(&mut p1, "two\x1blines"), proto::Outcome::Refused);
    assert_eq!(refused(&mut p1, &"x".repeat(COMPACT_TEXT_BYTES + 1)), proto::Outcome::Refused);
    let refused = p1.would_have_typed();
    assert_eq!(p1.typed(refused), 0, "a refused ask compacted");
    assert_eq!(agent_heard_to_here(&p1.daemon, "p1"), Vec::<String>::new());
}

#[test]
fn a_compaction_delivers_a_64_kib_focus_and_multiline_follow_up() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let focus = "é".repeat(COMPACT_TEXT_BYTES / 2);
    let follow_up = format!("{}\nnext", "y".repeat(COMPACT_TEXT_BYTES - 5));
    let submitted = |text: &str| {
        let mut encoded = zeno_vt::encode_paste(text, true);
        encoded.push(b'\r');
        encoded
    };
    let mut command = b"/compact ".to_vec();
    command.extend(submitted(&focus));
    let prompt = submitted(&follow_up);
    let agent = daemon.root().join("claude");
    zeno_harness::write_local_script(
        &agent,
        &format!(
            "{}\nprintf '\\033[?2004hPROBE-STATE:IDLE\\r\\nPROBE-PROMPT> '\n\
             head -c {} > \"$HOME/focus.received\"\n\
             printf '\\033[H\\033[2JPROBE-PROMPT> /compact [Pasted text #1]'\n\
             head -c 1 > \"$HOME/compact-return.received\"\n\
             printf '\\033[H\\033[2Jcompaction accepted\\r\\nPROBE-PROMPT> '\n\
             head -c {} > \"$HOME/follow-up.received\"\n\
             printf '\\033[H\\033[2JPROBE-PROMPT> [Pasted text #1 +2 lines]'\n\
             head -c 1 > \"$HOME/return.received\"\n\
             printf '\\033[H\\033[2Jfollow-up accepted\\r\\nPROBE-PROMPT> '\n\
             cat >/dev/null",
            zeno_harness::stty("raw -echo"),
            command.len(),
            prompt.len()
        ),
    );
    make(
        &mut control,
        proto::pane_request::Create {
            command: Some(format!("exec {}", agent.display())),
            ..create("p1", in_new_tab("t1"))
        },
    );
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    daemon.advance(QUIET);
    let mut p1 = Pane { daemon, control };
    let asked = p1.compact_then(Some(&focus), Some(&follow_up));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    let check = |file: &str, expected: &[u8]| {
        let file = p1.daemon.root().join("home").join(file);
        until_some(&format!("{} to be complete", file.display()), || {
            let bytes = std::fs::read(&file).ok()?;
            (bytes.len() == expected.len()).then_some(bytes)
        })
        .iter()
        .zip(expected)
        .position(|(got, want)| got != want)
    };
    p1.daemon.settle();
    assert_eq!(check("focus.received", &command), None, "compaction command bytes");
    until_text(&mut p1.control, "p1", "/compact [Pasted text #1]");
    p1.daemon.advance(SETTLE);
    assert_eq!(check("compact-return.received", b"\r"), None, "Return for the slash command");
    until_text(&mut p1.control, "p1", "compaction accepted");
    p1.daemon.advance(SETTLE);
    p1.daemon.advance(SETTLE);
    p1.daemon.advance(QUIET);
    assert_eq!(check("follow-up.received", &prompt), None, "follow-up prompt bytes");
    let returned = p1.daemon.root().join("home/return.received");
    until_some("the folded prompt to appear or be submitted", || {
        (read_text(&mut p1.control, "p1", 0, 0).text.contains("[Pasted text #1 +2 lines]")
            || returned.metadata().is_ok_and(|file| file.len() != 0))
        .then_some(())
    });
    p1.daemon.advance(SETTLE);
    assert_eq!(check("return.received", b"\r"), None, "only a second Return");
    until_text(&mut p1.control, "p1", "follow-up accepted");
    let settled = p1.daemon.advance(SETTLE);
    p1.until_pending(&[]);
    assert_eq!(p1.typed(settled), 2, "one compaction and one follow-up");
}

#[test]
fn a_wholly_folded_compaction_gives_up_its_follow_up() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let focus = "x".repeat(1600);
    let command_bytes = zeno_vt::encode_paste(&format!("/compact {focus}"), true).len() + 1;
    let agent = daemon.root().join("claude");
    zeno_harness::write_local_script(
        &agent,
        &format!(
            "{}\nprintf '\\033[?2004hPROBE-STATE:IDLE\\r\\nPROBE-PROMPT> '\n\
             head -c {command_bytes} >/dev/null\n\
             printf '\\033[H\\033[2JPROBE-PROMPT> [Pasted text #1]'\n\
             cat > \"$HOME/further-input\"",
            zeno_harness::stty("raw -echo"),
        ),
    );
    make(
        &mut control,
        proto::pane_request::Create {
            command: Some(format!("exec {}", agent.display())),
            ..create("p1", in_new_tab("t1"))
        },
    );
    daemon.until_agent_started("p1", proto::AgentState::Idle);
    let mut log = following(&daemon);
    let mut p1 = Pane { daemon, control };
    let asked = p1.compact_then(Some(&focus), Some("carry on"));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    p1.daemon.advance(QUIET);
    until_text(&mut p1.control, "p1", "PROBE-PROMPT> [Pasted text #1]");
    let settled = p1.daemon.advance(SETTLE);
    assert_eq!(
        log.count_logged(
            settled,
            &[
                r#""event":"daemon.compact.given_up""#,
                "folded the whole compaction command",
                r#""follow_up_dropped":"true""#,
            ],
        ),
        1,
    );
    p1.until_pending(&[]);
    assert!(
        std::fs::read(p1.daemon.root().join("home/further-input")).unwrap_or_default().is_empty()
    );
}

#[test]
fn an_oversized_canonical_compaction_never_reaches_the_prompt() {
    let mut p1 = Pane::with_an_agent();
    let mut log = following(&p1.daemon);
    let asked = p1.compact_then(Some(&"x".repeat(8192)), Some("carry on"));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    let settled = p1.daemon.advance(QUIET);
    assert_eq!(
        log.count_logged(
            settled,
            &[
                r#""event":"daemon.compact.given_up""#,
                "canonical mode",
                r#""follow_up_dropped":"true""#,
            ],
        ),
        1,
    );
    p1.until_pending(&[]);
    assert!(agent_heard_to_here(&p1.daemon, "p1").is_empty());
}

impl Pane {
    /// Asks for `p1`'s agent to have its context cleared, and then to be given `then`.
    fn clear_then(&mut self, then: Option<&str>) -> proto::Outcome {
        let clear = proto::pane_request::Clear {
            pane: "p1".to_string(),
            then: then.map(str::to_string),
            guards: None,
        };
        self.control.ask(pane(proto::pane_request::Request::Clear(clear))).outcome()
    }
}

/// A clear rides the compaction's queue: held while the agent works, typed once at its idle,
/// empty prompt, and followed by the prompt it was asked to carry on with.
#[test]
fn a_clear_asked_of_an_agent_at_work_is_typed_once_it_is_idle_and_then_its_prompt() {
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    assert_eq!(p1.clear_then(Some("read brief.md")), proto::Outcome::Done);
    assert!(p1.queued(), "the record says a line is queued for the agent");
    let at_work = p1.would_have_typed();
    assert_eq!(p1.typed(at_work), 0, "typed into an agent at work");

    p1.daemon.set_agent_state("p1", proto::AgentState::Idle);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("/clear");
    p1.until_painted();
    p1.daemon.advance(SETTLE);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("read brief.md");
    p1.until_painted();
    let followed = p1.would_have_typed();
    assert_eq!(p1.typed(followed), 2, "each typed once");
    assert_eq!(
        agent_heard_to_here(&p1.daemon, "p1"),
        ["working", "idle", "/clear", "read brief.md"]
    );
}

#[test]
fn close_after_turn_waits_for_the_prompt_that_follows_a_compaction() {
    let mut p1 = Pane::with_an_agent();
    // The agent's own command, typed at the shell, holds a close back for ten seconds.
    p1.daemon.advance(Duration::from_secs(10));
    assert_eq!(p1.compact_then(None, Some("long job")).outcome(), proto::Outcome::Done);
    let close = proto::pane_request::Close {
        pane: "p1".to_string(),
        after_turn: true,
        ..Default::default()
    };
    expect(&mut p1.control, pane(proto::pane_request::Request::Close(close)), proto::Outcome::Done);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("/compact");
    p1.until_painted();
    p1.daemon.advance(SETTLE);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("long job");
    p1.until_painted();
    p1.daemon.advance(Duration::from_secs(1));
    assert_eq!(snapshot(&mut p1.control).panes.len(), 1, "closed before the prompt's turn");

    p1.daemon.start_turn_unasked();
    p1.daemon.until_agent("p1", proto::AgentState::Working);
    p1.daemon.advance(Duration::from_secs(1));
    p1.daemon.end_turn_unasked();
    until_some("the finished agent's pane to close", || {
        snapshot(&mut p1.control).panes.is_empty().then_some(())
    });
}

/// A clear asked after a compaction not yet typed takes its place: the later ask is meant.
#[test]
fn a_clear_replaces_a_compaction_not_yet_typed() {
    let mut p1 = Pane::with_an_agent();
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    assert_eq!(p1.compact(Some("keep the notes")), proto::Outcome::Done);
    assert_eq!(p1.clear_then(None), proto::Outcome::Done);
    p1.daemon.set_agent_state("p1", proto::AgentState::Idle);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("/clear");
    p1.until_painted();
    let cleared = p1.would_have_typed();
    assert_eq!(p1.typed(cleared), 1, "the clear and nothing else");
    assert_eq!(agent_heard_to_here(&p1.daemon, "p1"), ["working", "idle", "/clear"]);
}

#[test]
fn a_clear_is_refused_where_nothing_could_type_it() {
    let daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut shell = Pane { daemon, control };
    assert_eq!(shell.clear_then(None), proto::Outcome::Refused, "a shell has no context");

    let mut p1 = Pane::with_an_agent();
    assert_eq!(p1.clear_then(Some("two\0lines")), proto::Outcome::Refused, "control character");
    let elsewhere = proto::pane_request::Clear { pane: "p9".to_string(), then: None, guards: None };
    let asked = p1.control.ask(pane(proto::pane_request::Request::Clear(elsewhere)));
    assert_eq!(asked.outcome(), proto::Outcome::NotThere);
    let refused = p1.would_have_typed();
    assert_eq!(p1.typed(refused), 0);
    assert_eq!(agent_heard_to_here(&p1.daemon, "p1"), Vec::<String>::new());
}

/// Claude Code's and Codex's hooks report a clear as the new session starts; the prompt the
/// clear was asked to be followed by is for that session, and is still typed.
#[test]
fn a_clears_prompt_is_typed_after_its_harness_reports_the_new_session() {
    let mut p1 = Pane::with_an_agent();
    assert_eq!(p1.clear_then(Some("read brief.md")), proto::Outcome::Done);
    p1.until_heard_line("/clear");
    p1.until_painted();
    let began = proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        clear: true,
        ..Default::default()
    };
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Report(began)),
        proto::Outcome::Done,
    );
    p1.daemon.advance(SETTLE);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("read brief.md");
}

/// Claude Code runs its hooks for a clear side by side, and its statusline beside them, so what
/// each reports of the one new session arrives in any order. None of them is another session.
#[test]
fn a_clears_prompt_is_typed_whatever_order_its_harness_reports_the_new_session_in() {
    let report = |report: proto::pane_request::Report| proto::pane_request::Report {
        pane: "p1".to_string(),
        ..report
    };
    let named =
        || proto::pane_request::Report { harness: "claude".to_string(), ..Default::default() };
    let forgotten = report(proto::pane_request::Report { clear: true, ..Default::default() });
    let cleared = report(proto::pane_request::Report {
        context_change: proto::ContextChangeKind::Cleared.into(),
        ..named()
    });
    let session =
        |id: &str| report(proto::pane_request::Report { session: Some(id.to_string()), ..named() });
    let statusline = |id: &str| {
        report(proto::pane_request::Report { context_session: Some(id.to_string()), ..named() })
    };
    let after = [&forgotten, &cleared, &session("s-2"), &statusline("s-2")].map(Clone::clone);
    for order in [[0, 1, 2, 3], [1, 0, 2, 3], [2, 1, 0, 3], [3, 2, 1, 0], [3, 0, 1, 2]] {
        let mut p1 = Pane::with_an_agent();
        let tell = |p1: &mut Pane, said: &proto::pane_request::Report| {
            let said = pane(proto::pane_request::Request::Report(said.clone()));
            p1.control.ask(said);
        };
        tell(&mut p1, &session("s-1"));
        tell(&mut p1, &statusline("s-1"));
        assert_eq!(p1.clear_then(Some("read brief.md")), proto::Outcome::Done);
        p1.until_heard_line("/clear");
        p1.until_painted();

        for said in order {
            tell(&mut p1, &after[said]);
        }

        let pending = p1.record().pending;
        let kept = [i32::from(proto::PanePending::FollowUp)];
        assert_eq!(pending, kept, "the prompt was dropped by reports in the order {order:?}");
        p1.daemon.advance(SETTLE);
        p1.daemon.advance(QUIET);
        p1.until_heard_line("read brief.md");
    }
}

/// Whoever asked for the clear was answered when it was queued, so a prompt that is then not
/// typed is told to the helper's parent.
#[test]
fn a_clears_prompt_that_is_not_typed_is_told_to_the_helpers_parent() {
    let mut p1 = Pane::with_an_agent();
    let command = p1.daemon.agent_path().display().to_string();
    let create = proto::pane_request::Create {
        command: Some(command),
        ..helper("p2", "p1", among_helpers("t2", "p1's helpers"))
    };
    make(&mut p1.control, create);
    p1.daemon.until_agent_started("p2", proto::AgentState::Idle);
    p1.daemon.set_agent_state("p2", proto::AgentState::Working);
    let clear = proto::pane_request::Clear {
        pane: "p2".to_string(),
        then: Some("read brief.md".to_string()),
        guards: None,
    };
    let clear = pane(proto::pane_request::Request::Clear(clear));
    expect(&mut p1.control, clear, proto::Outcome::Done);

    p1.daemon.type_into("p2", "quit");

    let mut log = following(&p1.daemon);
    until_some("the lost prompt to be logged", || {
        let here = p1.daemon.advance(QUIET);
        let lost = [r#""event":"daemon.compact.prompt_lost""#, r#""tells":"p1""#];
        (log.count_logged(here, &lost) == 1).then_some(())
    });
    until_some("the parent to be told", || {
        p1.daemon.advance(QUIET);
        let woken = |line: &String| line.starts_with("[zeno]") && line.contains("from @zeno");
        p1.heard().iter().any(woken).then_some(())
    });
}

/// A clear guarded by the context it was asked in is not refused by the new context it began
/// itself, though the harness reports that context before the typist looks again.
#[test]
fn a_guarded_clears_prompt_is_typed_after_the_context_it_began() {
    let mut p1 = Pane::with_an_agent();
    let context = until_some("the agent's context to be numbered", || {
        Some(p1.record().context_generation).filter(|context| *context > 0)
    });
    let clear = proto::pane_request::Clear {
        pane: "p1".to_string(),
        then: Some("read brief.md".to_string()),
        guards: Some(proto::pane_request::Guards {
            expect_context: Some(context),
            ..Default::default()
        }),
    };
    let asked = p1.control.ask(pane(proto::pane_request::Request::Clear(clear)));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    p1.until_heard_line("/clear");
    p1.until_painted();
    let began = proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        clear: true,
        ..Default::default()
    };
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Report(began)),
        proto::Outcome::Done,
    );
    assert_eq!(p1.record().context_generation, context + 1);
    p1.daemon.advance(SETTLE);
    p1.daemon.advance(QUIET);
    p1.until_heard_line("read brief.md");
}

/// A cancel that comes after its operation's compaction was typed says so, where one naming an
/// operation never used says nothing was queued.
#[test]
fn a_cancel_after_its_compaction_was_typed_says_the_work_was_typed() {
    let mut p1 = Pane::with_an_agent();
    let ask = |p1: &mut Pane, operation: &str, cancel: bool| {
        let guards = proto::pane_request::Guards {
            operation: Some(operation.to_string()),
            cancel,
            ..Default::default()
        };
        let compact = proto::pane_request::Compact {
            pane: "p1".to_string(),
            guards: Some(guards),
            ..Default::default()
        };
        p1.control.ask(pane(proto::pane_request::Request::Compact(compact)))
    };
    let never = ask(&mut p1, "never-used", true);
    assert_eq!(never.outcome(), proto::Outcome::AlreadySo);
    assert_eq!(never.answer.reason, "");
    assert_eq!(ask(&mut p1, "tidy", false).outcome(), proto::Outcome::Done);
    p1.until_heard_line("/compact");
    p1.until_painted();
    p1.daemon.advance(SETTLE);
    let late = ask(&mut p1, "tidy", true);
    assert_eq!(late.outcome(), proto::Outcome::AlreadySo);
    assert_eq!(late.answer.reason, proto::CANCEL_ALREADY_TYPED);
}

/// A request decided on facts a moment old says what it assumed, and the daemon refuses it when
/// the pane has moved on, naming the guard that failed.
#[test]
fn a_guarded_compaction_is_refused_once_its_pane_has_moved_on() {
    let mut p1 = Pane::with_an_agent();
    let context = until_some("the agent's context to be numbered", || {
        Some(p1.record().context_generation).filter(|context| *context > 0)
    });
    let mut guarded = |guards: proto::pane_request::Guards| {
        let compact = proto::pane_request::Compact {
            pane: "p1".to_string(),
            guards: Some(guards),
            ..Default::default()
        };
        p1.control.ask(pane(proto::pane_request::Request::Compact(compact)))
    };
    let session = guarded(proto::pane_request::Guards {
        expect_session: Some("another".to_string()),
        ..Default::default()
    });
    assert_eq!(session.outcome(), proto::Outcome::Refused);
    assert!(session.answer.reason.starts_with("guard session:"), "{}", session.answer.reason);
    let moved = guarded(proto::pane_request::Guards {
        expect_context: Some(context + 1),
        ..Default::default()
    });
    assert!(
        moved.answer.reason.starts_with("guard context_generation:"),
        "{}",
        moved.answer.reason
    );
    let unnamed = guarded(proto::pane_request::Guards { cancel: true, ..Default::default() });
    assert_eq!(unnamed.outcome(), proto::Outcome::AlreadySo, "there is no unnamed work to cancel");
    let still = guarded(proto::pane_request::Guards {
        expect_context: Some(context),
        expect_no_session: true,
        ..Default::default()
    });
    assert_eq!(still.outcome(), proto::Outcome::Done, "{}", still.answer.reason);
    p1.until_heard_line("/compact");
}

/// A context window belongs to the model, so it outlives a compaction but not the session: a
/// pane whose adapter names another session forgets the last one's window.
#[test]
fn a_new_session_forgets_the_last_sessions_window() {
    let mut p1 = Pane::with_an_agent();
    let said = |session: &str, window: Option<u64>| proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        session: Some(session.to_string()),
        context_window_tokens: window,
        ..Default::default()
    };
    let window = |p1: &mut Pane| p1.record().facts.and_then(|facts| facts.context_window_tokens);
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Report(said("a", Some(1_000_000)))),
        proto::Outcome::Done,
    );
    assert_eq!(window(&mut p1), Some(1_000_000));
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Report(said("a", None))),
        proto::Outcome::AlreadySo,
    );
    assert_eq!(window(&mut p1), Some(1_000_000), "the same session keeps it");
    let _ = p1.control.ask(pane(proto::pane_request::Request::Report(said("b", None))));
    assert_eq!(window(&mut p1), None, "another session's model may differ");
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Report(said("c", Some(200_000)))),
        proto::Outcome::Done,
    );
    assert_eq!(window(&mut p1), Some(200_000), "a new session's own window stands");
}

impl Pane {
    /// Says the agent's context was compacted, as `claude`'s PostCompact hook does.
    fn compacted(&mut self, boundary: &str) {
        let mut report = proto::pane_request::Report {
            pane: "p1".to_string(),
            harness: "claude".to_string(),
            context_change_id: Some(boundary.to_string()),
            ..Default::default()
        };
        report.set_context_change(proto::ContextChangeKind::Compacted);
        expect(
            &mut self.control,
            pane(proto::pane_request::Request::Report(report)),
            proto::Outcome::Done,
        );
    }

    /// Has the daemon type the compaction asked for and see it taken.
    fn compaction_taken(&mut self) {
        self.daemon.advance(QUIET);
        self.until_heard(1);
        self.until_painted();
        self.daemon.advance(SETTLE);
        until_some("the compaction to be taken", || self.record().pending.is_empty().then_some(()));
    }
}

/// Claude Code fires no hook for a `/compact` typed at its prompt, so the idle its last turn
/// reported would stand over its screen while the compaction ran. Taken, a compaction the daemon
/// typed reads working until the agent says its context was compacted, and then idle again: a
/// chore, which leaves no finish behind.
#[test]
fn a_compaction_the_daemon_typed_reads_working_until_the_context_is_compacted() {
    let mut p1 = Pane::with_an_agent();
    p1.hook_reports(proto::AgentState::Idle, None);
    assert_eq!(p1.compact(Some("keep the parser notes")), proto::Outcome::Done);
    p1.compaction_taken();
    p1.daemon.until_agent("p1", proto::AgentState::Working);
    p1.compacted("boundary-1");
    p1.daemon.until_agent("p1", proto::AgentState::Idle);
    assert!(!p1.record().finished_unseen, "a compaction is no turn worth telling of");
}

#[test]
fn a_manual_compaction_ends_its_own_work_but_not_a_queued_prompts_turn() {
    use proto::AgentState::{Idle, Working};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum First {
        Compaction,
        SubmittedPrompt,
        WorkingReport,
    }

    for first in [First::Compaction, First::SubmittedPrompt, First::WorkingReport] {
        let mut p1 = Pane::with_an_agent();
        p1.hook_reports(Working, None);
        p1.daemon.until_agent("p1", Working);
        p1.reports_compacting();

        match first {
            First::Compaction => {}
            First::SubmittedPrompt => {
                p1.daemon.type_into(
                    "p1",
                    "hook --agent claude --submitted-prompt queued-input --submitted-prompt-id queued-turn",
                );
                assert_eq!(crate::attribution::until_reported(&p1.daemon, 1), ["hook 0"]);
            }
            First::WorkingReport => p1.hook_reports(Working, Some("")),
        }

        let mut finished = proto::pane_request::Report {
            pane: "p1".into(),
            harness: "claude".into(),
            context_change_id: Some("manual-compact".into()),
            facts: [("compacting".into(), "false".into())].into(),
            ..Default::default()
        };
        finished.set_context_change(proto::ContextChangeKind::Compacted);
        expect(
            &mut p1.control,
            pane(proto::pane_request::Request::Report(finished)),
            proto::Outcome::Done,
        );
        if first == First::Compaction {
            p1.daemon.until_agent("p1", Idle);
            p1.hook_reports(Working, Some(""));
            p1.daemon.until_agent("p1", Working);
        }
        p1.daemon.settle();
        let recorded = p1.record();
        assert_eq!(recorded.agent_state(), Working, "first report: {first:?}");
        assert_eq!(
            recorded.context_change.and_then(|change| change.id).as_deref(),
            Some("manual-compact")
        );
    }
}

/// A harness can report one compaction twice. A copy that arrives once the next compaction has
/// begun names a change already heard, and leaves that compaction reading working.
#[test]
fn a_compaction_reported_again_leaves_the_next_one_working() {
    let mut p1 = Pane::with_an_agent();
    p1.hook_reports(proto::AgentState::Idle, None);
    assert_eq!(p1.compact(None), proto::Outcome::Done);
    p1.compaction_taken();
    p1.daemon.until_agent("p1", proto::AgentState::Working);
    p1.compacted("boundary-1");
    p1.daemon.until_agent("p1", proto::AgentState::Idle);

    assert_eq!(p1.compact(None), proto::Outcome::Done);
    p1.daemon.advance(QUIET);
    p1.until_heard(2);
    p1.daemon.advance(SETTLE);
    until_some("the second compaction to be taken", || {
        p1.record().pending.is_empty().then_some(())
    });
    p1.daemon.until_agent("p1", proto::AgentState::Working);
    let mut again = proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        context_change_id: Some("boundary-1".to_string()),
        ..Default::default()
    };
    again.set_context_change(proto::ContextChangeKind::Compacted);
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Report(again)),
        proto::Outcome::AlreadySo,
    );
    p1.daemon.settle();
    assert_eq!(
        p1.record().agent_state(),
        proto::AgentState::Working,
        "the first compaction's report, heard again, ended the second"
    );
    p1.compacted("boundary-2");
    p1.daemon.until_agent("p1", proto::AgentState::Idle);
}

/// A compaction never seen to finish - no report, and a screen the rules never read at work -
/// reads working only for so long.
#[test]
fn a_compaction_never_seen_to_finish_stops_reading_working() {
    let mut p1 = Pane::with_an_agent();
    p1.hook_reports(proto::AgentState::Idle, None);
    assert_eq!(p1.compact(None), proto::Outcome::Done);
    p1.compaction_taken();
    p1.daemon.until_agent("p1", proto::AgentState::Working);
    p1.daemon.advance(Duration::from_mins(10));
    p1.daemon.until_agent("p1", proto::AgentState::Idle);
}

/// A compaction read working without the agent's hooks is a chore all the same: a pane that had
/// finished something is still done once it has run.
#[test]
fn a_compaction_read_working_leaves_a_done_pane_done() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    p1.daemon.type_into("p1", "some work of mine");
    p1.hook_reports(Working, Some(""));
    p1.daemon.until_agent("p1", Working);
    p1.hook_reports(Idle, None);
    p1.daemon.until_agent("p1", Idle);
    assert_eq!(p1.record().shown_state(), proto::PaneState::Done);

    assert_eq!(p1.compact(None), proto::Outcome::Done);
    p1.compaction_taken();
    p1.daemon.until_agent("p1", Working);
    p1.compacted("boundary-1");
    p1.daemon.until_agent("p1", Idle);
    assert_eq!(p1.record().shown_state(), proto::PaneState::Done);
}
