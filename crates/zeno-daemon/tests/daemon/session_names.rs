//! A pane's name kept in step with its agent's session name (MIP-5, section 10; Fencil:
//! pane-and-session-name-sync). The agent is
//! the harness's fake, under `claude`'s manifest, whose `[session] rename` is `/rename {name}`:
//! it writes down every line it reads, so what the daemon typed into it is on disk. What the
//! harness calls its session reaches the daemon as a report, as Claude Code's statusline sends
//! it.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::persistence::{record, stop, until_restored, until_saved};
use crate::reopen::{close, reopened};
use crate::support::*;
use crate::verbs::{ended, ending, guards, line};

/// How long nothing may have been typed into a pane before the doorbell types there.
const QUIET: Duration = Duration::from_secs(3);

/// How long after a line is typed the doorbell looks whether its agent took it.
const SEEN_TAKEN: Duration = Duration::from_secs(1);

/// How long the doorbell gives an agent to take a line before pressing Return for it again, and how
/// many times it does.
const ANSWER: Duration = Duration::from_secs(5);
const PRESSES: usize = 6;

const NAME_TYPED: &str = r#""event":"session.name.typed""#;
const LINE_TYPED: &str = r#""event":"plugin.line.typed""#;

/// A Return queued for a line left in the prompt.
const LEFT_RETURN_QUEUED: &str = r#""event":"msg.line.left_return_queued""#;
const LEFT_UNSENT: &str = r#""event":"msg.line.left_unsent""#;

const CLAUDE_TITLE_RECORDS: &str =
    include_str!("../../../../corpus/claude-code-2.1.351/session-titles.jsonl");

#[test]
fn claude_statusline_preserves_who_chose_each_recorded_title() {
    let mut pane = Pane::named(None);
    let transcript = pane.daemon.root().join("Claude's title.jsonl");
    let mut written = String::new();
    for (line, (key, from_session)) in
        CLAUDE_TITLE_RECORDS.lines().zip([("aiTitle", true), ("customTitle", false)])
    {
        let record: serde_json::Value = serde_json::from_str(line).unwrap();
        let title = record[key].as_str().unwrap();
        written.push_str(line);
        written.push('\n');
        std::fs::write(&transcript, &written).unwrap();
        pane.claude_statusline(&transcript, record["sessionId"].as_str().unwrap(), title);
        assert_eq!(pane.name_is_from_session(), from_session, "{title}");
    }
}

#[test]
fn a_long_claude_session_keeps_the_users_title() {
    let mut pane = Pane::named(None);
    let record: serde_json::Value =
        serde_json::from_str(CLAUDE_TITLE_RECORDS.lines().last().unwrap()).unwrap();
    let session = record["sessionId"].as_str().unwrap();
    let title = record["customTitle"].as_str().unwrap();
    let transcript = pane.daemon.root().join(format!("{session}.jsonl"));
    let mut file = std::fs::File::create(&transcript).unwrap();
    write!(file, "{CLAUDE_TITLE_RECORDS}").unwrap();
    writeln!(file, "{}", serde_json::json!({"type": "user", "message": "x".repeat((1 << 20) + 1)}))
        .unwrap();
    let session_files = transcript.with_extension("");
    std::fs::create_dir(&session_files).unwrap();
    std::fs::write(
        session_files.join("custom-title.json"),
        include_str!("../../../../corpus/claude-code-2.1.351/custom-title.json"),
    )
    .unwrap();

    pane.claude_statusline(&transcript, session, title);
    assert!(!pane.name_is_from_session(), "{title}");
}

struct Pane {
    daemon: Daemon,
    control: Control,
}

impl Pane {
    fn claude_statusline(&mut self, transcript: &Path, session: &str, title: &str) {
        let statusline = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../extras/harnesses/claude/plugin/statusline.sh"
        );
        let input = serde_json::json!({
            "session_name": title,
            "session_id": session,
            "transcript_path": transcript
        });
        let mut script = Command::new("/bin/sh")
            .args([statusline, "/bin/cat"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("ZENO_DAEMON", env!("CARGO_BIN_EXE_zeno-daemon"))
            .env("ZENO_DAEMON_SOCKET", self.daemon.socket_path())
            .env("ZENO_PANE", "p1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        write!(script.stdin.take().unwrap(), "{input}").unwrap();
        assert!(script.wait().unwrap().success());
        until_some("the statusline's name in the pane", || {
            (self.label().as_deref() == Some(title)).then_some(())
        });
    }

    /// A daemon with pane `p1`, named `label` when given, at its shell.
    fn named(label: Option<&str>) -> Pane {
        let daemon = Daemon::start_detecting();
        let mut control = daemon.connect();
        let create = proto::pane_request::Create {
            name: label.map(str::to_string),
            ..create("p1", in_new_tab("t1"))
        };
        make(&mut control, create);
        Pane { daemon, control }
    }

    /// The agent idle in pane `p1`, with nothing typed there of late, on a daemon whose clock the
    /// test holds.
    fn held() -> Pane {
        let daemon = Daemon::start_held();
        let mut control = daemon.connect();
        make(
            &mut control,
            proto::pane_request::Create {
                command: Some(format!("exec '{}'", daemon.agent_path().display())),
                ..create("p1", in_new_tab("t1"))
            },
        );
        daemon.until_agent_started("p1", proto::AgentState::Idle);
        daemon.advance(QUIET);
        Pane { daemon, control }
    }

    /// [`Pane::held`], renamed to `label`, which sits in the prompt of an agent discarding every
    /// Return.
    fn held_with_an_unsent_rename(label: &str) -> Pane {
        let mut p1 = Pane::held();
        p1.daemon.type_into("p1", "heedless");
        p1.until_painted("heedless");
        p1.renamed(label);
        p1.daemon.advance(QUIET);
        until_text(&mut p1.control, "p1", &format!("PROBE-PROMPT> /rename {label}"));
        p1
    }

    /// Moves the daemon's clock on by `wait`, `times` over.
    fn pass(&self, wait: Duration, times: usize) -> u64 {
        (0..times).fold(0, |_, _| self.daemon.advance(wait))
    }

    /// Waits until the agent has read `line` and painted what it made of it.
    fn until_painted(&mut self, line: &str) {
        let heard = until_some(&format!("the agent to read {line:?}"), || {
            let heard = std::fs::read_to_string(self.heard_file()).ok()?;
            heard.lines().any(|heard| heard == line).then(|| heard.lines().count())
        });
        until_text(&mut self.control, "p1", &format!("tick {heard}"));
    }

    fn renamed(&mut self, label: &str) {
        let rename =
            proto::pane_request::Rename { pane: "p1".to_string(), name: Some(label.to_string()) };
        expect(
            &mut self.control,
            pane(proto::pane_request::Request::Rename(rename)),
            proto::Outcome::Done,
        );
    }

    /// What the harness says its session is called, as `claude`'s statusline would.
    fn reports(&mut self, session_name: &str) {
        let report = proto::pane_request::Report {
            pane: "p1".to_string(),
            harness: "claude".to_string(),
            session_name: Some(session_name.to_string()),
            ..Default::default()
        };
        let asked = self.control.ask(pane(proto::pane_request::Request::Report(report)));
        assert!(
            matches!(asked.outcome(), proto::Outcome::Done | proto::Outcome::AlreadySo),
            "the report was refused: {}",
            asked.answer.reason
        );
    }

    fn clears_context(&mut self) -> Asked {
        let mut report = proto::pane_request::Report {
            pane: "p1".to_string(),
            harness: "claude".to_string(),
            ..Default::default()
        };
        report.set_context_change(proto::ContextChangeKind::Cleared);
        expect(
            &mut self.control,
            pane(proto::pane_request::Request::Report(report)),
            proto::Outcome::Done,
        )
    }

    fn label(&mut self) -> Option<String> {
        snapshot(&mut self.control)
            .panes
            .into_iter()
            .find(|record| record.pane == "p1")
            .and_then(|record| record.name)
    }

    /// Whether the API says the pane's name came from its session, and what its record says.
    fn name_is_from_session(&mut self) -> bool {
        let record = record(&snapshot(&mut self.control), "p1").name_from_session;
        let mut api = self.daemon.api();
        let snapshot = api.subscribe(&[api::Topic::Panes]).snapshot().clone();
        assert_eq!(snapshot.panes[0].name_from_session, record);
        record
    }

    fn heard_file(&self) -> PathBuf {
        self.daemon.root().join("home/fake-agent-heard")
    }

    /// The renames the agent has read.
    fn renames_heard(&self) -> Vec<String> {
        std::fs::read_to_string(self.heard_file())
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with("/rename"))
            .map(str::to_string)
            .collect()
    }

    /// Posts `body` to the agent, which wakes it, at work too if `delivery` is now.
    fn posts(&mut self, body: &str, delivery: proto::Delivery) {
        let post = proto::msg_request::Post {
            body: body.to_string(),
            to: vec!["p1".to_string()],
            delivery: delivery.into(),
            ..Default::default()
        };
        let caller = proto::msg_request::Caller {
            as_name: Some("integrator".to_string()),
            ..Default::default()
        };
        self.asks(caller, proto::msg_request::Request::Post(post));
    }

    fn asks(&mut self, caller: proto::msg_request::Caller, request: proto::msg_request::Request) {
        let service = proto::request::Service::Msg(proto::MsgRequest {
            caller: Some(caller),
            request: Some(request),
        });
        expect(&mut self.control, service, proto::Outcome::Done);
    }

    /// How many wakes the doorbell has typed into the agent.
    fn rings_heard(&self) -> usize {
        let heard = std::fs::read_to_string(self.heard_file()).unwrap_or_default();
        heard.lines().filter(|line| line.contains("[zeno] ")).count()
    }

    /// Has the daemon type a line of its own into the idle agent, and waits until it is taken. The
    /// doorbell types a pane's name before any such line, so a name wanted until now, and
    /// allowed, has been heard.
    fn until_line_typed(&self) {
        self.has_line_typed();
        assert_eq!(ended(&self.daemon, "fence"), ending("done", "", "", "line"));
    }

    /// Asks the daemon to type a line of its own into the agent.
    fn has_line_typed(&self) {
        let asked = self.daemon.api().ask(line("p1", "a line", guards("fence")));
        assert_eq!(asked.outcome(), api::Outcome::Done, "{:?}", asked.answer);
    }

    /// Rings the agent at work and has it read what it was rung for. The doorbell presses Return
    /// for such a ring only after typing any name wanted until now, and allowed.
    fn rung_at_work(&mut self) {
        let before = self.rings_heard();
        self.posts("a message", proto::Delivery::Now);
        until("the agent to be rung", || self.rings_heard() > before, ());
        let caller =
            proto::msg_request::Caller { pane: Some("p1".to_string()), ..Default::default() };
        self.asks(caller, proto::msg_request::Request::Read(proto::msg_request::Read::default()));
    }

    fn until_renamed(&self, line: &str) {
        until_some(&format!("the agent to read {line:?}"), || {
            self.renames_heard().iter().any(|heard| heard == line).then_some(())
        });
    }
}

#[test]
fn a_pane_renamed_names_its_agents_session_once_the_agent_is_idle() {
    let mut p1 = Pane::named(None);
    p1.daemon.run_agent("p1");
    p1.daemon.set_agent_state("p1", proto::AgentState::Working);
    p1.renamed("🤖 A");
    p1.rung_at_work();
    assert_eq!(p1.renames_heard(), Vec::<String>::new(), "typed into an agent at work");

    p1.daemon.set_agent_state("p1", proto::AgentState::Idle);
    p1.until_renamed("/rename 🤖 A");
    p1.until_line_typed();
    assert_eq!(p1.renames_heard(), ["/rename 🤖 A"], "typed once");
}

#[test]
fn a_pane_named_when_it_was_made_names_the_session_of_the_agent_started_in_it() {
    let p1 = Pane::named(Some("builder"));
    p1.daemon.run_agent("p1");
    p1.until_renamed("/rename builder");
}

#[test]
fn a_session_renamed_in_its_harness_renames_the_pane_and_nothing_is_typed_back() {
    let mut p1 = Pane::named(None);
    p1.daemon.run_agent("p1");
    p1.reports("");
    p1.reports("critic");
    assert_eq!(p1.label().as_deref(), Some("critic"));
    p1.reports("critic");
    p1.until_line_typed();
    assert_eq!(p1.renames_heard(), Vec::<String>::new());

    // A person renaming the pane while the statusline still says the old name.
    p1.renamed("reviewer");
    p1.reports("critic");
    assert_eq!(p1.label().as_deref(), Some("reviewer"), "the old name, said again, is not news");
    p1.until_renamed("/rename reviewer");
}

/// A client hides a name its harness may have written about a wake, so it asks where a name came
/// from. A person's rename settles that, even to the very text the pane took.
#[test]
fn a_name_taken_from_the_session_is_marked_until_somebody_renames_the_pane() {
    let mut p1 = Pane::named(None);
    assert!(!p1.name_is_from_session(), "no name is no mark");

    p1.reports("Read galaxy+ocean message");
    assert!(p1.name_is_from_session());
    p1.reports("Read galaxy+ocean message");
    assert!(p1.name_is_from_session(), "said again, it is the same name from the same place");

    p1.renamed("Read galaxy+ocean message");
    assert!(!p1.name_is_from_session(), "a rename adopts the text");
    assert_eq!(p1.label().as_deref(), Some("Read galaxy+ocean message"));

    p1.reports("another");
    assert!(p1.name_is_from_session(), "the session renamed again");
    let unnamed = proto::pane_request::Rename { pane: "p1".to_string(), name: None };
    let unnamed = pane(proto::pane_request::Request::Rename(unnamed));
    expect(&mut p1.control, unnamed, proto::Outcome::Done);
    assert!(!p1.name_is_from_session(), "no name is no mark");
}

#[test]
fn clearing_a_session_drops_its_inherited_title() {
    let mut p1 = Pane::named(None);
    p1.daemon.run_agent("p1");
    p1.reports("old session");
    assert!(p1.name_is_from_session());
    expect(&mut p1.control, subscribe_request(), proto::Outcome::Done);

    let cleared = p1.clears_context();
    assert_eq!(p1.label(), None);
    assert!(!p1.name_is_from_session());
    assert!(cleared.events.iter().any(|event| matches!(
        &event.event,
        Some(proto::event::Event::PaneChanged(change))
            if change.pane.as_ref().is_some_and(|pane| pane.pane == "p1" && pane.name.is_none())
    )));
    p1.until_line_typed();
    assert!(p1.renames_heard().is_empty());
    p1.reports("new session");
    assert_eq!(p1.label().as_deref(), Some("new session"));
    assert!(p1.name_is_from_session());
}

#[test]
fn clearing_a_session_reapplies_a_given_name_even_with_confirmation_pending() {
    let mut p1 = Pane::held();
    p1.renamed("my pane");
    p1.daemon.advance(QUIET);
    p1.until_painted("/rename my pane");
    p1.clears_context();
    assert_eq!(p1.label().as_deref(), Some("my pane"));
    assert!(!p1.name_is_from_session());
    p1.daemon.advance(QUIET);
    until_some("the given pane name to be typed again", || {
        (p1.renames_heard() == ["/rename my pane", "/rename my pane"]).then_some(())
    });
}

/// A name given to the pane is handed to the session, which then says it back or says something
/// else first, and neither makes it the session's.
#[test]
fn a_given_name_is_not_marked_by_the_session_saying_it_or_starting_with_another() {
    let mut p1 = Pane::named(Some("the build"));
    p1.reports("Ok");
    assert_eq!(p1.label().as_deref(), Some("the build"));
    assert!(!p1.name_is_from_session());
    p1.reports("the build");
    assert!(!p1.name_is_from_session());

    p1.reports("reviewer");
    assert_eq!(p1.label().as_deref(), Some("reviewer"));
    assert!(p1.name_is_from_session(), "renamed in its harness, the pane took a name");
}

/// A restart that lost the mark would show a wake's title as a name somebody gave.
#[test]
fn the_mark_survives_a_restart_a_handoff_and_a_reopen() {
    let mut p1 = Pane::named(None);
    make(&mut p1.control, create("p2", beside("p1", proto::Side::Down)));
    p1.reports("a title");
    until_saved(&p1.daemon, "label_from_session");

    stop(&mut p1.daemon, &mut p1.control);
    p1.daemon.restart();
    p1.control = p1.daemon.connect();
    until_restored(&mut p1.control, 2);
    assert_eq!(p1.label().as_deref(), Some("a title"));
    assert!(p1.name_is_from_session(), "restarted");

    let answer = p1.daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    p1.control = p1.daemon.connect();
    assert!(p1.name_is_from_session(), "handed over");

    close(&mut p1.control, "p1");
    reopened(&mut p1.control, "p1", "t9");
    assert!(p1.name_is_from_session(), "reopened");
}

#[test]
fn the_name_a_session_starts_with_gives_way_to_the_name_its_pane_already_has() {
    let mut p1 = Pane::named(Some("lexer"));
    // Before detection has found the agent, as a statusline can report.
    p1.reports("resumed session");
    assert_eq!(p1.label().as_deref(), Some("lexer"));
    p1.daemon.run_agent("p1");
    p1.until_renamed("/rename lexer");
    p1.reports("lexer");
    p1.reports("parser");
    assert_eq!(p1.label().as_deref(), Some("parser"), "a rename after the session started");
    p1.until_line_typed();
    assert_eq!(p1.renames_heard(), ["/rename lexer"]);
}

/// The word a pane goes by until somebody names it is the daemon's, and not a name for the
/// session: typing it in would rename every agent's session after a word nobody chose, and the
/// session keeps whatever it is called.
#[test]
fn the_word_a_pane_was_drawn_is_never_typed_into_its_session() {
    let mut p1 = Pane::named(None);
    p1.daemon.run_agent("p1");
    p1.until_line_typed();
    assert_eq!(p1.renames_heard(), Vec::<String>::new());
    p1.reports("resumed");
    assert_eq!(p1.label().as_deref(), Some("resumed"), "the session's name still names the pane");
}

/// A session's name may be one another pane has, since given names may repeat, but not another
/// pane's callsign: the pane keeps the name it has rather than one it could never be reached by.
#[test]
fn a_session_name_another_panes_callsign_does_not_rename_the_pane() {
    let mut p1 = Pane::named(None);
    let p2 = proto::pane_request::Create {
        name: Some("critic".to_string()),
        ..create("p2", beside("p1", proto::Side::Right))
    };
    make(&mut p1.control, p2);
    let callsign = snapshot(&mut p1.control)
        .panes
        .into_iter()
        .find(|record| record.pane == "p2")
        .and_then(|record| record.callsign)
        .expect("p2 was drawn a callsign");
    p1.daemon.run_agent("p1");
    p1.reports("");
    p1.reports(&callsign);
    assert_eq!(p1.label(), None);
    p1.reports("critic");
    assert_eq!(p1.label().as_deref(), Some("critic"), "another pane's given name is free to share");
}

#[test]
fn a_session_name_needs_its_agent_and_counts_only_from_the_agent_in_the_pane() {
    let mut p1 = Pane::named(None);
    p1.daemon.run_agent("p1");
    let unnamed = proto::pane_request::Report {
        pane: "p1".to_string(),
        session_name: Some("x".to_string()),
        ..Default::default()
    };
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Report(unnamed)),
        proto::Outcome::Refused,
    );
    let other = proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "codex".to_string(),
        session_name: Some("x".to_string()),
        ..Default::default()
    };
    p1.control.ask(pane(proto::pane_request::Request::Report(other)));
    assert_eq!(p1.label(), None);
}

/// A session's name too long to keep is not a reason to lose the rest of the report: the
/// statusline sends the context, model and cost beside it, and a refusal would drop them all.
#[test]
fn a_session_name_too_long_to_keep_leaves_the_rest_of_its_report() {
    let mut p1 = Pane::named(None);
    p1.daemon.run_agent("p1");
    let report = proto::pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        session_name: Some("x".repeat(200)),
        context_used: Some(42.0),
        ..Default::default()
    };
    expect(
        &mut p1.control,
        pane(proto::pane_request::Request::Report(report)),
        proto::Outcome::Done,
    );
    let record =
        snapshot(&mut p1.control).panes.into_iter().find(|record| record.pane == "p1").unwrap();
    assert_eq!(record.facts.and_then(|facts| facts.context_used), Some(42.0));
    assert_eq!(record.name, None, "the name was not taken");
}

/// A rename left unsent in the prompt - Claude Code drops the Return of what is typed while it
/// starts - and the pane renamed again before it was seen taken: the first is sent, and then the
/// second, rather than the second waiting for good on a prompt the first still fills.
#[test]
fn a_pane_renamed_again_while_its_last_rename_sits_unsent_names_the_session_both_times() {
    let mut p1 = Pane::named(None);
    p1.daemon.run_starting_agent("p1");
    p1.renamed("first");
    until_text(&mut p1.control, "p1", "PROBE-PROMPT> /rename first");
    p1.renamed("second");
    p1.until_renamed("/rename second");
    assert_eq!(p1.renames_heard(), ["/rename first", "/rename second"]);
}

/// A rename whose Return was not taken and whose agent went to work, as Codex took up a first
/// prompt with `/rename` still in its composer: it is given up then, and once the agent is idle
/// with the rename alone in its prompt, Return is pressed for it again, rather than leaving it
/// there to hold every later wake.
#[test]
fn a_rename_left_in_the_prompt_as_its_agent_went_to_work_is_sent_once_it_is_idle() {
    let p1 = Pane::held_with_an_unsent_rename("cxp");
    let mut logging = following(&p1.daemon);
    p1.daemon.unblock_agent_unasked();
    p1.daemon.until_agent("p1", proto::AgentState::Working);
    let at_work = p1.pass(ANSWER, 2);
    // By the log alone: the agent discards whatever Return reaches it.
    let given_up = r#""event":"session.name.given_up""#;
    assert_eq!(logging.count_logged(at_work, &[given_up]), 1);
    assert_eq!(logging.count_logged(at_work, &[LEFT_RETURN_QUEUED]), 0, "a Return pressed at work");

    p1.daemon.end_turn_unasked();
    p1.daemon.until_agent("p1", proto::AgentState::Idle);
    let idle = p1.daemon.advance(QUIET);
    assert_eq!(logging.count_logged(idle, &[LEFT_RETURN_QUEUED]), 1);
    p1.until_renamed("/rename cxp");
    assert_eq!(p1.renames_heard(), ["/rename cxp"], "typed again");
}

/// A rename whose every Return was swallowed while its agent stayed idle is given up, and no more
/// Returns are pressed for it. Once the agent takes Returns again, a message posted to it finds
/// the rename alone in the prompt and has Return pressed for it, rather than waiting on it as
/// somebody's draft for good.
#[test]
fn a_rename_whose_returns_ran_out_is_sent_when_a_later_post_finds_it() {
    let mut p1 = Pane::held_with_an_unsent_rename("cxp");
    let mut logging = following(&p1.daemon);
    let all = p1.pass(ANSWER, PRESSES + 2);
    assert_eq!(logging.count_logged(all, &[LEFT_UNSENT]), 1);

    p1.daemon.end_turn_unasked();
    let later = p1.pass(ANSWER, 2);
    assert_eq!(
        logging.count_logged(later, &[LEFT_RETURN_QUEUED]),
        0,
        "sent with its Returns spent"
    );
    assert_eq!(p1.renames_heard(), Vec::<String>::new(), "sent with its Returns spent");

    p1.posts("the brief", proto::Delivery::WhenIdle);
    let found = p1.daemon.settle();
    assert_eq!(logging.count_logged(found, &[LEFT_RETURN_QUEUED]), 1);
    p1.until_renamed("/rename cxp");
}

/// A pane renamed while a line typed into its agent is not yet seen taken: the name waits for the
/// line, and for the quiet after it, and no longer. On the machine's clock, since the doorbell
/// looks at every advance of a held one, whether or not it meant to.
#[test]
fn a_name_given_as_a_line_is_typed_follows_the_line() {
    let mut p1 = Pane::named(None);
    p1.daemon.run_agent("p1");
    p1.has_line_typed();
    p1.until_painted("a line");
    p1.renamed("builder");
    // Half what the doorbell sleeps with nothing to do, which is how long it took when nothing
    // had it look again.
    zeno_harness::until_within(
        "the agent to read its new name",
        Duration::from_secs(30),
        || p1.renames_heard() == ["/rename builder"],
        (),
    );
}

/// The other way about: a line asked for while a name typed is not yet seen taken. The look that
/// sees it taken comes late, when the name could be typed again, and does not type it again.
#[test]
fn a_line_asked_for_as_a_name_is_typed_follows_the_name() {
    let mut p1 = Pane::held();
    let mut logging = following(&p1.daemon);
    p1.renamed("builder");
    p1.daemon.settle();
    p1.until_painted("/rename builder");
    p1.has_line_typed();
    let quiet = p1.daemon.advance(QUIET);
    assert_eq!(logging.count_logged(quiet, &[NAME_TYPED]), 1, "the name was typed again");
    assert_eq!(logging.count_logged(quiet, &[LINE_TYPED]), 1);
}

/// A message posted while a line typed is not yet seen taken rings the agent after it, too.
#[test]
fn a_ring_due_as_a_line_is_typed_follows_the_line() {
    let mut p1 = Pane::held();
    p1.has_line_typed();
    p1.daemon.settle();
    p1.until_painted("a line");
    p1.posts("a message", proto::Delivery::WhenIdle);
    p1.daemon.advance(QUIET);
    until("the agent to be rung", || p1.rings_heard() == 1, ());
}

/// The three quiet seconds before a ring are for somebody who may still be typing, which Zeno
/// naming the session is not. Most new agents are renamed as soon as they are idle.
#[test]
fn a_ring_does_not_wait_out_the_quiet_after_a_name_its_agent_took() {
    let mut p1 = Pane::held();
    p1.renamed("builder");
    p1.daemon.settle();
    p1.until_painted("/rename builder");
    p1.posts("a message", proto::Delivery::WhenIdle);
    p1.daemon.settle();
    assert_eq!(p1.rings_heard(), 0, "rung before the name was seen taken");
    p1.daemon.advance(SEEN_TAKEN);
    until("the agent to be rung", || p1.rings_heard() == 1, ());
}

/// A name and a message that both wait on a line are typed one at a time, the name first, even by
/// a look so late that the prompt could take either.
#[test]
fn a_name_and_a_ring_that_wait_on_a_line_follow_it_in_turn() {
    let mut p1 = Pane::held();
    let mut logging = following(&p1.daemon);
    p1.has_line_typed();
    p1.daemon.settle();
    p1.until_painted("a line");
    p1.renamed("builder");
    p1.posts("a message", proto::Delivery::WhenIdle);
    let quiet = p1.daemon.advance(QUIET);
    assert_eq!(logging.count_logged(quiet, &[NAME_TYPED]), 1, "the name did not come first");
    p1.until_painted("/rename builder");
    assert_eq!(p1.rings_heard(), 0, "rung with the name just typed");
    p1.daemon.advance(QUIET);
    until("the agent to be rung", || p1.rings_heard() == 1, ());
}

/// With `name_sessions = false` a pane's name is never typed into its agent's session, while a
/// session renamed in its harness still renames the pane, which types nothing.
#[test]
fn with_naming_off_nothing_is_typed_and_the_session_still_names_the_pane() {
    let mut p1 = Pane::named(None);
    let off =
        proto::session_request::Request::SetNameSessions(proto::SetNameSessions { name: false });
    expect(&mut p1.control, session(off), proto::Outcome::Done);
    p1.daemon.run_agent("p1");
    p1.renamed("builder");
    p1.until_line_typed();
    assert_eq!(p1.renames_heard(), Vec::<String>::new(), "typed with naming off");
    p1.reports("");
    p1.reports("critic");
    assert_eq!(p1.label().as_deref(), Some("critic"));

    let on =
        proto::session_request::Request::SetNameSessions(proto::SetNameSessions { name: true });
    expect(&mut p1.control, session(on), proto::Outcome::Done);
    p1.renamed("reviewer");
    p1.until_renamed("/rename reviewer");
}
