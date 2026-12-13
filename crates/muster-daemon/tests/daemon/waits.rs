//! A wait an agent declared that its next turn does not end: one until a process exits, which
//! ends when the process does and wakes the agent with a message from `@muster`, and one that runs
//! out, from a harness nothing wakes or carried through a turn Muster typed. The agent is the
//! harness's fake under `claude`'s manifest, idle at its prompt, which writes down every line it
//! reads, so a wake typed into it is on disk.

use std::process::Command;
use std::time::Duration;

use crate::support::*;

struct Pane {
    daemon: Daemon,
    control: Control,
}

impl Pane {
    /// A daemon with the fake agent idle in pane `p1`.
    fn with_an_agent() -> Pane {
        Pane::on(Daemon::start_detecting())
    }

    /// [`Pane::with_an_agent`], on a daemon whose clock the test holds.
    fn held() -> Pane {
        Pane::on(Daemon::start_held())
    }

    fn on(daemon: Daemon) -> Pane {
        let mut control = daemon.connect();
        make(&mut control, create("p1", in_new_tab("t1")));
        daemon.run_agent("p1");
        Pane { daemon, control }
    }

    /// Declares a wait on `waiting`, until `until_exits` exits when it names a process.
    fn declares(&mut self, waiting: &str, until_exits: Option<u32>) -> Asked {
        let report = proto::pane_request::Report {
            pane: "p1".to_string(),
            waiting: Some(waiting.to_string()),
            waiting_until_exits: until_exits,
            ..Default::default()
        };
        self.control.ask(pane(proto::pane_request::Request::Report(report)))
    }

    fn declares_from(&mut self, sender: &str) -> Asked {
        self.control.ask(pane(proto::pane_request::Request::Report(proto::pane_request::Report {
            pane: "p1".to_string(),
            waiting: Some("the review".to_string()),
            waiting_until_message_from: Some(sender.to_string()),
            ..Default::default()
        })))
    }

    /// Declares a wait on a message from any of `senders`, as a client from protocol 1.21 does.
    fn declares_from_any(&mut self, senders: &[&str]) -> Asked {
        self.control.ask(pane(proto::pane_request::Request::Report(proto::pane_request::Report {
            pane: "p1".to_string(),
            waiting: Some("the reviews".to_string()),
            waiting_until_messages_from: senders
                .iter()
                .map(|sender| (*sender).to_string())
                .collect(),
            ..Default::default()
        })))
    }

    /// The senders the agent's declared wait ends on, as its facts keep them.
    fn waits_on_senders(&mut self) -> Vec<String> {
        let records = snapshot(&mut self.control).panes;
        records
            .into_iter()
            .find(|record| record.pane == "p1")
            .and_then(|record| record.facts)
            .map(|facts| facts.waiting_until_messages_from)
            .unwrap_or_default()
    }

    fn types_directly(&self, text: &str) {
        use proto::input_event::{Input, Perform, perform::Action};
        let mut input = muster_harness::Input::connect(self.daemon.socket_path());
        input.send(
            "p1",
            Input::Perform(Perform {
                action: Some(Action::Raw(format!("{text}\r").into_bytes())),
                key: None,
            }),
        );
    }

    /// Reports `state` as `claude`'s hooks do, with the empty wait its prompt hook sends.
    fn hook_reports(&mut self, state: proto::AgentState) {
        let mut report = proto::pane_request::Report {
            pane: "p1".to_string(),
            harness: "claude".to_string(),
            waiting: (state == proto::AgentState::Working).then(String::new),
            ..Default::default()
        };
        report.set_state(state);
        expect(
            &mut self.control,
            pane(proto::pane_request::Request::Report(report)),
            proto::Outcome::Done,
        );
    }

    /// What the agent waits on, and the process whose exit ends it.
    fn waiting_on(&mut self) -> Option<(String, Option<u32>)> {
        let records = snapshot(&mut self.control).panes;
        let facts = records.into_iter().find(|record| record.pane == "p1")?.facts?;
        Some((facts.waiting?, facts.waiting_until_exits))
    }

    /// Has the agent's manifest say nothing wakes it when its jobs end, as Codex's does not.
    fn unwoken_by_its_jobs(&mut self) {
        let path = self.daemon.root().join("home/.muster/agent-detection/claude.toml");
        let manifest = std::fs::read_to_string(&path).expect("the harness wrote it");
        let unwoken: String = manifest
            .lines()
            .filter(|line| !line.starts_with("wakes_when_jobs_end"))
            .flat_map(|line| [line, "\n"])
            .collect();
        assert_ne!(unwoken, manifest, "the harness's manifest says its jobs wake it");
        std::fs::write(&path, unwoken).expect("the override is rewritten");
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

    /// Declares a wait in a turn of the agent's, as an agent does before ending it to wait.
    fn turn_declaring(&mut self, waiting: &str) {
        self.hook_reports(proto::AgentState::Working);
        let asked = self.declares(waiting, None);
        assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
        self.hook_reports(proto::AgentState::Idle);
        assert_eq!(self.waiting_on(), Some((waiting.to_string(), None)));
    }

    /// Asserts that the wait the agent declared, with nothing to end it, runs out at [`LIMIT`] and
    /// not before. The daemon dates it from its first look, which it takes now.
    #[track_caller]
    fn runs_out_at_the_limit(&mut self) {
        self.daemon.settle();
        self.daemon.advance(LIMIT.saturating_sub(EXIT_LOOK));
        assert!(self.waiting_on().is_some(), "it ran out before the limit");
        self.daemon.advance(EXIT_LOOK);
        assert_eq!(self.waiting_on(), None, "it did not run out at the limit");
    }

    /// Waits until the daemon's log holds `event`.
    fn until_logged(&self, event: &str) {
        let log = self.daemon.root().join("daemon.log");
        let logged = || std::fs::read_to_string(&log).is_ok_and(|log| log.contains(event));
        until(&format!("the daemon to log {event}"), logged, ());
    }

    fn finished_unseen(&mut self) -> bool {
        let records = snapshot(&mut self.control).panes;
        records.into_iter().find(|record| record.pane == "p1").is_some_and(|r| r.finished_unseen)
    }

    fn until_wait_over(&mut self) {
        let log = self.daemon.root().join("daemon.log");
        until(
            "the declared wait to end",
            || self.waiting_on().is_none(),
            || {
                let log = std::fs::read_to_string(&log).unwrap_or_default();
                log.lines()
                    .filter(|line| !line.contains("daemon.request.answered"))
                    .rev()
                    .take(30)
                    .collect::<Vec<_>>()
                    .join("\n")
            },
        );
    }

    /// Every wake the doorbell typed into the agent.
    fn rings_heard(&self) -> Vec<String> {
        std::fs::read_to_string(self.daemon.root().join("home/fake-agent-heard"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("[muster] "))
            .map(str::to_string)
            .collect()
    }
}

/// How long a wait nothing ends lasts.
const LIMIT: Duration = Duration::from_mins(10);

/// How often the daemon looks for a process an agent waits on.
const EXIT_LOOK: Duration = Duration::from_secs(1);

/// A process that runs until it is killed, as a background job does until it is done.
fn job() -> std::process::Child {
    Command::new("sleep").arg("600").spawn().expect("sleep runs")
}

#[test]
fn a_wait_until_a_process_exits_ends_with_it_and_wakes_the_agent() {
    let mut p1 = Pane::held();
    let mut job = job();
    let asked = p1.declares("the full gate", Some(job.id()));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    assert_eq!(p1.waiting_on(), Some(("the full gate".to_string(), Some(job.id()))));

    for _ in 0..3 {
        p1.daemon.advance(EXIT_LOOK);
    }
    assert!(p1.waiting_on().is_some(), "ended with its process still running");
    assert_eq!(p1.rings_heard(), Vec::<String>::new());

    job.kill().expect("the job is killed");
    job.wait().expect("and reaped");
    p1.daemon.advance(EXIT_LOOK);
    assert_eq!(p1.waiting_on(), None, "it outlasted its process");
    let rings = until_some("the agent to be woken", || {
        Some(p1.rings_heard()).filter(|rings| !rings.is_empty())
    });
    assert!(rings[0].contains("from @muster"), "{rings:?}");
}

/// A wait whose process exited stands while the agent cannot be told, and ends once it is: a
/// wait cleared with its wake refused would leave the agent idle with nothing to start its turn.
#[test]
fn a_wait_whose_wake_cannot_be_posted_stands_until_it_is() {
    use std::os::unix::fs::PermissionsExt;
    let mut p1 = Pane::with_an_agent();
    let mut job = job();
    let asked = p1.declares("the full gate", Some(job.id()));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    // The message store, made before its first write and left unwritable, refuses the wake.
    let store = p1.daemon.socket_path().with_extension("msg");
    std::fs::create_dir_all(&store).expect("the store's directory is made");
    let writable = |mode| {
        let permissions = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&store, permissions).expect("the store's mode is set");
    };
    writable(0o555);

    job.kill().expect("the job is killed");
    job.wait().expect("and reaped");
    p1.until_logged("msg.wait.untold");
    let standing = p1.waiting_on();
    writable(0o755);
    assert_eq!(standing, Some(("the full gate".to_string(), Some(job.id()))), "ended untold");
    assert_eq!(p1.rings_heard(), Vec::<String>::new());

    until_some("the wait to end once its wake is posted", || {
        p1.waiting_on().is_none().then_some(())
    });
    let rings = until_some("the agent to be woken", || {
        Some(p1.rings_heard()).filter(|rings| !rings.is_empty())
    });
    assert!(rings[0].contains("from @muster"), "{rings:?}");
}

/// A wait whose agent can never be told is given up after the limit a wait nothing ends has:
/// the pane reads idle again rather than waiting for good, which somebody notices.
#[test]
fn a_wait_whose_wake_is_refused_for_good_ends_after_the_limit() {
    use std::os::unix::fs::PermissionsExt;
    let mut p1 = Pane::held();
    let mut job = job();
    let asked = p1.declares("the full gate", Some(job.id()));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    let store = p1.daemon.socket_path().with_extension("msg");
    std::fs::create_dir_all(&store).expect("the store's directory is made");
    let unwritable = std::fs::Permissions::from_mode(0o555);
    std::fs::set_permissions(&store, unwritable).expect("the store's mode is set");

    job.kill().expect("the job is killed");
    job.wait().expect("and reaped");
    p1.runs_out_at_the_limit();
    p1.until_logged("msg.wait.given_up");
    let writable = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(&store, writable).expect("the store's mode is set back");
    assert_eq!(p1.rings_heard(), Vec::<String>::new());
}

/// Neither a turn ending nor a prompt's hook ends a wait on a process; the agent saying no wait
/// itself does.
#[test]
fn a_wait_on_a_process_outlasts_turns_and_prompts() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::with_an_agent();
    let mut job = job();
    let asked = p1.declares("the full gate", Some(job.id()));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    p1.hook_reports(Working);
    p1.hook_reports(Idle);
    p1.hook_reports(Working);
    p1.hook_reports(Idle);
    assert_eq!(p1.waiting_on(), Some(("the full gate".to_string(), Some(job.id()))));

    let asked = p1.declares("", None);
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    assert_eq!(p1.waiting_on(), None, "the agent said it waits on nothing");
    job.kill().expect("the job is killed");
    job.wait().expect("and reaped");
}

#[test]
fn a_wait_on_a_process_already_gone_is_refused() {
    let mut p1 = Pane::with_an_agent();
    let mut done = Command::new("true").spawn().expect("true runs");
    done.wait().expect("and is reaped");
    let asked = p1.declares("the full gate", Some(done.id()));
    assert_eq!(asked.outcome(), proto::Outcome::Refused);
    assert!(asked.answer.reason.contains("already exited"), "{}", asked.answer.reason);
    assert_eq!(p1.waiting_on(), None);
}

/// A wait from a harness that nothing wakes when its jobs end runs out, and the turn it held back
/// is finished, so the pane reads idle and a helper's parent hears of it.
#[test]
fn a_wait_from_a_harness_its_jobs_do_not_wake_runs_out() {
    let mut p1 = Pane::held();
    p1.unwoken_by_its_jobs();
    p1.turn_declaring("the full gate");
    assert!(!p1.finished_unseen(), "waiting is not done");
    p1.runs_out_at_the_limit();
    assert!(p1.finished_unseen(), "the turn it held back is finished");
}

/// Claude Code's own jobs wake it, so a wait it declared lasts until a turn ends without it; one
/// carried through a compaction Muster typed runs out, since the job may have woken it inside
/// that turn, after which no turn comes to end the wait.
#[test]
fn a_wait_its_jobs_end_has_no_limit_until_it_is_carried() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::held();
    p1.turn_declaring("the full gate");
    p1.daemon.advance(LIMIT * 2);
    assert_eq!(p1.waiting_on(), Some(("the full gate".to_string(), None)), "it ran out");

    // With `work` in its focus the fake agent would read working on screen for good while its
    // hook says idle; whether the pane then read idle as the wait ran out would turn on whether
    // detection had read that screen before the hook's report came.
    let compact = proto::pane_request::Compact {
        pane: "p1".to_string(),
        focus: Some("keep the notes".to_string()),
        then: None,
        guards: None,
    };
    let asked = p1.control.ask(pane(proto::pane_request::Request::Compact(compact)));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    until_some("the compaction to be typed", || {
        let heard = std::fs::read_to_string(p1.daemon.root().join("home/fake-agent-heard"));
        heard.ok().filter(|heard| heard.contains("/compact keep the notes"))
    });
    p1.hook_reports(Working);
    p1.hook_reports(Idle);
    assert_eq!(p1.waiting_on(), Some(("the full gate".to_string(), None)), "carried");
    p1.runs_out_at_the_limit();
    assert!(p1.finished_unseen(), "the turn it held back is finished");
}

/// A wait carried through a turn Muster typed is still limited in the daemon a pane is handed
/// to: taken over as the agent's own, it would last until a turn that may never come.
#[test]
fn a_carried_wait_is_still_limited_after_a_handoff() {
    use proto::AgentState::{Idle, Working};
    let mut p1 = Pane::held();
    p1.turn_declaring("the full gate");
    let compact = proto::pane_request::Compact {
        pane: "p1".to_string(),
        focus: Some("keep the work notes".to_string()),
        then: None,
        guards: None,
    };
    let asked = p1.control.ask(pane(proto::pane_request::Request::Compact(compact)));
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    until_some("the compaction to be typed", || {
        let heard = std::fs::read_to_string(p1.daemon.root().join("home/fake-agent-heard"));
        heard.ok().filter(|heard| heard.contains("/compact keep the work notes"))
    });
    p1.hook_reports(Working);
    p1.hook_reports(Idle);
    assert_eq!(p1.waiting_on(), Some(("the full gate".to_string(), None)), "carried");

    let answer = p1.daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    p1.control = p1.daemon.connect();
    assert_eq!(p1.waiting_on(), Some(("the full gate".to_string(), None)), "handed over");
    p1.runs_out_at_the_limit();
}

#[test]
fn a_reviewers_message_ends_the_wait_before_the_worker_reports_completion() {
    use proto::AgentState::{Idle, Working};
    use proto::msg_request::{self, Request};
    let mut worker = Pane::with_an_agent();
    make(&mut worker.control, create("p2", in_new_tab("t2")));
    worker.daemon.run_agent("p2");
    worker.hook_reports(Working);
    let declared = worker.declares_from("p2");
    assert_eq!(declared.outcome(), proto::Outcome::Done, "{}", declared.answer.reason);
    worker.hook_reports(Idle);
    let message = |from: &str, request| {
        proto::request::Service::Msg(proto::MsgRequest {
            caller: Some(msg_request::Caller {
                pane: Some(from.to_string()),
                ..Default::default()
            }),
            request: Some(request),
        })
    };
    expect(
        &mut worker.control,
        message(
            "p2",
            Request::Post(msg_request::Post {
                to: vec!["p1".to_string()],
                body: "review complete".to_string(),
                ..Default::default()
            }),
        ),
        proto::Outcome::Done,
    );
    until_some("the review wake to reach the worker", || {
        (!worker.rings_heard().is_empty()).then_some(())
    });
    worker.hook_reports(Working);
    expect(
        &mut worker.control,
        message("p1", Request::Read(msg_request::Read::default())),
        proto::Outcome::Done,
    );
    expect(
        &mut worker.control,
        message(
            "p1",
            Request::Post(msg_request::Post {
                to: vec!["p2".to_string()],
                body: "work complete".to_string(),
                ..Default::default()
            }),
        ),
        proto::Outcome::Done,
    );
    worker.hook_reports(Idle);
    assert_eq!(worker.waiting_on(), None, "the review arrived and the worker finished");
}

fn message(from: &str, request: proto::msg_request::Request) -> proto::request::Service {
    proto::request::Service::Msg(proto::MsgRequest {
        caller: Some(proto::msg_request::Caller {
            pane: Some(from.to_string()),
            ..Default::default()
        }),
        request: Some(request),
    })
}

fn review_from(from: &str) -> proto::request::Service {
    message(
        from,
        proto::msg_request::Request::Post(proto::msg_request::Post {
            to: vec!["p1".to_string()],
            body: "review complete".to_string(),
            ..Default::default()
        }),
    )
}

#[test]
fn an_unrelated_message_keeps_a_sender_wait_and_a_renamed_reviewers_message_ends_it() {
    use proto::AgentState::{Idle, Working};
    use proto::msg_request::{self, Request};
    let mut worker = Pane::with_an_agent();
    for (pane, tab) in [("p2", "t2"), ("p3", "t3")] {
        make(&mut worker.control, create(pane, in_new_tab(tab)));
        worker.daemon.run_agent(pane);
    }
    let records = snapshot(&mut worker.control).panes;
    let reviewer = records.iter().find(|r| r.pane == "p2").unwrap().callsign.as_deref().unwrap();
    worker.hook_reports(Working);
    assert_eq!(worker.declares_from(reviewer).outcome(), proto::Outcome::Done);
    worker.hook_reports(Idle);
    expect(&mut worker.control, review_from("p3"), proto::Outcome::Done);
    until_some("the unrelated wake", || (!worker.rings_heard().is_empty()).then_some(()));
    worker.hook_reports(Working);
    expect(
        &mut worker.control,
        message("p1", Request::Read(msg_request::Read::default())),
        proto::Outcome::Done,
    );
    worker.hook_reports(Idle);
    assert!(worker.waiting_on().is_some(), "the unrelated sender ended the wait");
    expect(
        &mut worker.control,
        pane(proto::pane_request::Request::Rename(proto::pane_request::Rename {
            pane: "p2".to_string(),
            name: Some("finished reviewer".to_string()),
        })),
        proto::Outcome::Done,
    );
    expect(&mut worker.control, review_from("p2"), proto::Outcome::Done);
    worker.until_wait_over();
}

#[test]
fn a_review_wait_survives_handoff_and_waits_for_delivery_past_a_dialog() {
    use proto::AgentState::{Blocked, Idle};
    let mut worker = Pane::with_an_agent();
    make(&mut worker.control, create("p2", in_new_tab("t2")));
    worker.daemon.run_agent("p2");
    assert_eq!(worker.declares_from("p2").outcome(), proto::Outcome::Done);
    let replaced = worker.daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);
    worker.control = worker.daemon.connect();
    worker.daemon.set_agent_state("p1", Blocked);
    worker.hook_reports(Blocked);
    expect(&mut worker.control, review_from("p2"), proto::Outcome::Done);
    assert!(worker.waiting_on().is_some(), "posting is not delivery");
    worker.daemon.set_agent_state("p1", Idle);
    worker.hook_reports(Idle);
    worker.until_wait_over();
}

#[test]
fn hooks_reading_the_requested_senders_message_end_the_wait() {
    use proto::msg_request::{self, Request};
    let mut worker = Pane::with_an_agent();
    make(&mut worker.control, create("p2", in_new_tab("t2")));
    worker.daemon.run_agent("p2");
    expect(
        &mut worker.control,
        message(
            "p1",
            Request::Join(msg_request::Join { name: None, group: Some("reviews".to_string()) }),
        ),
        proto::Outcome::Done,
    );
    worker.daemon.set_agent_state("p1", proto::AgentState::Working);
    let at_work = || {
        message(
            "p1",
            Request::Read(msg_request::Read {
                hook: msg_request::read::Hook::AtWork as i32,
                ..Default::default()
            }),
        )
    };
    expect(&mut worker.control, at_work(), proto::Outcome::Done);
    assert_eq!(worker.declares_from("p2").outcome(), proto::Outcome::Done);
    let urgent = message(
        "p2",
        Request::Post(msg_request::Post {
            to: vec!["p1".to_string()],
            body: "review complete".to_string(),
            delivery: proto::Delivery::Now.into(),
            ..Default::default()
        }),
    );
    expect(&mut worker.control, urgent, proto::Outcome::Done);
    assert!(worker.waiting_on().is_some(), "the hooks have not fetched it yet");
    expect(&mut worker.control, at_work(), proto::Outcome::Done);
    assert!(worker.waiting_on().is_none());
}

/// The person is named as a post's `--to` names them, and their answer ends the wait as an
/// agent's does, while another agent's message leaves it standing.
#[test]
fn a_wait_on_the_human_ends_with_the_persons_message() {
    use proto::AgentState::{Idle, Working};
    let mut worker = worker_beside(&[("p2", "t2")]);
    let declared = worker.declares_from("@human");
    assert_eq!(declared.outcome(), proto::Outcome::Done, "{}", declared.answer.reason);
    worker.hook_reports(Idle);
    expect(&mut worker.control, review_from("p2"), proto::Outcome::Done);
    until_some("the other agent's wake", || (!worker.rings_heard().is_empty()).then_some(()));
    worker.hook_reports(Working);
    reads(&mut worker);
    worker.hook_reports(Idle);
    assert!(worker.waiting_on().is_some(), "another agent's message ended a wait on the human");

    let from_the_person = proto::request::Service::Msg(proto::MsgRequest {
        caller: Some(proto::msg_request::Caller::default()),
        request: Some(proto::msg_request::Request::Post(proto::msg_request::Post {
            to: vec!["p1".to_string()],
            body: "yes, go ahead".to_string(),
            ..Default::default()
        })),
    });
    expect(&mut worker.control, from_the_person, proto::Outcome::Done);
    worker.until_wait_over();
}

/// A wait on a participant that had no pane when it was declared ends on its answer from the
/// pane it has taken the name in since.
#[test]
fn a_wait_on_a_name_ends_when_it_answers_from_a_pane_it_took_the_name_in() {
    use proto::msg_request::{self, Request};
    let mut worker = worker_beside(&[("p2", "t2")]);
    let join = |caller: msg_request::Caller| {
        proto::request::Service::Msg(proto::MsgRequest {
            caller: Some(caller),
            request: Some(Request::Join(msg_request::Join {
                name: Some("reader".to_string()),
                group: None,
            })),
        })
    };
    let shell = msg_request::Caller { as_name: Some("reader".to_string()), ..Default::default() };
    expect(&mut worker.control, join(shell), proto::Outcome::Done);
    let declared = worker.declares_from("reader");
    assert_eq!(declared.outcome(), proto::Outcome::Done, "{}", declared.answer.reason);
    worker.hook_reports(proto::AgentState::Idle);
    let in_pane = msg_request::Caller { pane: Some("p2".to_string()), ..Default::default() };
    expect(&mut worker.control, join(in_pane), proto::Outcome::Done);
    expect(&mut worker.control, review_from("p2"), proto::Outcome::Done);
    worker.until_wait_over();
}

#[test]
fn sender_waits_refuse_unknown_ambiguous_and_self_targets_without_changing_facts() {
    let mut worker = Pane::with_an_agent();
    for sender in ["missing", "", "p1"] {
        let answer = worker.declares_from(sender);
        assert_eq!(answer.outcome(), proto::Outcome::Refused, "{sender}: {}", answer.answer.reason);
        assert_eq!(worker.waiting_on(), None);
    }
    for (pane_id, tab) in [("p2", "t2"), ("p3", "t3")] {
        make(&mut worker.control, create(pane_id, in_new_tab(tab)));
        expect(
            &mut worker.control,
            pane(proto::pane_request::Request::Rename(proto::pane_request::Rename {
                pane: pane_id.to_string(),
                name: Some("reviewer".to_string()),
            })),
            proto::Outcome::Done,
        );
    }
    assert_eq!(worker.declares_from("reviewer").outcome(), proto::Outcome::Refused);
}

#[test]
fn a_direct_reply_ends_the_wait_on_the_human() {
    for with_hook in [false, true] {
        let mut worker = Pane::with_an_agent();
        let declared = worker.declares_from("@human");
        assert_eq!(declared.outcome(), proto::Outcome::Done, "{}", declared.answer.reason);
        assert_eq!(worker.waits_on_senders(), ["@human"]);

        worker.daemon.start_turn_unasked();
        worker.daemon.until_agent("p1", proto::AgentState::Working);
        assert_eq!(worker.waits_on_senders(), ["@human"], "a turn without a reply ended the wait");
        worker.daemon.end_turn_unasked();
        worker.daemon.until_agent("p1", proto::AgentState::Idle);

        if with_hook {
            worker.types_directly("the human answered");
            until_text(&mut worker.control, "p1", "tick 1");
            worker.hook_reports(proto::AgentState::Working);
        } else {
            worker.types_directly("working");
            worker.daemon.until_agent("p1", proto::AgentState::Working);
        }
        assert!(worker.waiting_on().is_none(), "the human started a turn (hook: {with_hook})");

        let again = worker.declares_from("@human");
        assert_eq!(again.outcome(), proto::Outcome::Done, "{}", again.answer.reason);
        worker.hook_reports(proto::AgentState::Working);
        assert_eq!(worker.waits_on_senders(), ["@human"], "the same prompt ended a fresh wait");
    }
}

#[test]
fn a_direct_reply_does_not_end_a_wait_only_on_another_pane() {
    let mut worker = Pane::with_an_agent();
    make(&mut worker.control, create("p2", in_new_tab("t2")));
    let declared = worker.declares_from("p2");
    assert_eq!(declared.outcome(), proto::Outcome::Done, "{}", declared.answer.reason);

    worker.types_directly("working");
    worker.daemon.until_agent("p1", proto::AgentState::Working);
    assert_eq!(worker.waits_on_senders(), ["p2"]);
}

#[test]
fn a_programmatic_send_does_not_end_a_wait_on_the_human() {
    let mut worker = Pane::with_an_agent();
    let declared = worker.declares_from("@human");
    assert_eq!(declared.outcome(), proto::Outcome::Done, "{}", declared.answer.reason);

    worker.daemon.set_agent_state("p1", proto::AgentState::Working);
    worker.hook_reports(proto::AgentState::Working);
    assert_eq!(worker.waits_on_senders(), ["@human"]);
}

/// Pane `p1` and the panes `others`, each with an agent, and `p1` working: a turn in which what
/// `p1` reads is read in the turn it declares in.
fn worker_beside(others: &[(&str, &str)]) -> Pane {
    let mut worker = Pane::with_an_agent();
    for &(pane, tab) in others {
        make(&mut worker.control, create(pane, in_new_tab(tab)));
        worker.daemon.run_agent(pane);
    }
    worker.hook_reports(proto::AgentState::Working);
    worker
}

fn reads(worker: &mut Pane) {
    expect(
        &mut worker.control,
        message("p1", proto::msg_request::Request::Read(proto::msg_request::Read::default())),
        proto::Outcome::Done,
    );
}

#[test]
fn an_answer_read_before_the_wait_is_declared_leaves_nothing_to_wait_for() {
    let mut worker = worker_beside(&[("p2", "t2")]);
    expect(&mut worker.control, review_from("p2"), proto::Outcome::Done);
    reads(&mut worker);
    let declared = worker.declares_from("p2");
    assert_eq!(declared.outcome(), proto::Outcome::AlreadySo, "{}", declared.answer.reason);
    worker.hook_reports(proto::AgentState::Idle);
    assert_eq!(worker.waiting_on(), None, "p2 had answered in this turn");
}

/// The deadline goes with the wait it was for: left on the report, it would have the daemon
/// refuse the report as a deadline with no wait.
#[test]
fn an_answer_read_before_a_wait_with_a_deadline_leaves_nothing_to_wait_for() {
    let mut worker = worker_beside(&[("p2", "t2")]);
    expect(&mut worker.control, review_from("p2"), proto::Outcome::Done);
    reads(&mut worker);
    let report = proto::pane_request::Report {
        pane: "p1".to_string(),
        waiting: Some("the review".to_string()),
        waiting_until_message_from: Some("p2".to_string()),
        waiting_deadline_after_ms: Some(45 * 60 * 1000),
        ..Default::default()
    };
    let declared = worker.control.ask(pane(proto::pane_request::Request::Report(report)));
    assert_eq!(declared.outcome(), proto::Outcome::AlreadySo, "{}", declared.answer.reason);
    assert_eq!(worker.waiting_on(), None, "p2 had answered in this turn");
}

#[test]
fn an_answer_read_in_an_earlier_turn_does_not_end_a_later_wait() {
    let mut worker = worker_beside(&[("p2", "t2")]);
    expect(&mut worker.control, review_from("p2"), proto::Outcome::Done);
    reads(&mut worker);
    worker.hook_reports(proto::AgentState::Idle);
    worker.hook_reports(proto::AgentState::Working);
    assert_eq!(worker.declares_from("p2").outcome(), proto::Outcome::Done);
    worker.hook_reports(proto::AgentState::Idle);
    assert!(worker.waiting_on().is_some(), "p2's earlier answer ended a wait for the next one");
}

#[test]
fn an_answer_read_before_posting_a_follow_up_does_not_end_a_wait_for_its_answer() {
    let mut worker = worker_beside(&[("p2", "t2")]);
    expect(&mut worker.control, review_from("p2"), proto::Outcome::Done);
    reads(&mut worker);
    expect(
        &mut worker.control,
        message(
            "p1",
            proto::msg_request::Request::Post(proto::msg_request::Post {
                to: vec!["p2".to_string()],
                body: "fixed, please check again".to_string(),
                ..Default::default()
            }),
        ),
        proto::Outcome::Done,
    );
    assert_eq!(worker.declares_from("p2").outcome(), proto::Outcome::Done);
    worker.hook_reports(proto::AgentState::Idle);
    assert!(worker.waiting_on().is_some(), "the first answer ended a wait for the second");
}

#[test]
fn another_senders_message_read_first_does_not_end_the_wait() {
    let mut worker = worker_beside(&[("p2", "t2"), ("p3", "t3")]);
    expect(&mut worker.control, review_from("p3"), proto::Outcome::Done);
    reads(&mut worker);
    assert_eq!(worker.declares_from("p2").outcome(), proto::Outcome::Done);
    worker.hook_reports(proto::AgentState::Idle);
    assert!(worker.waiting_on().is_some(), "p3 is not who the wait is on");
}

/// A wait declared again after one of its senders answered in the same turn waits on the rest,
/// rather than ending on an answer the agent has already read.
#[test]
fn an_answer_read_before_a_wait_on_several_leaves_the_others_to_wait_for() {
    let mut worker = worker_beside(&[("p2", "t2"), ("p3", "t3")]);
    expect(&mut worker.control, review_from("p2"), proto::Outcome::Done);
    reads(&mut worker);
    let declared = worker.declares_from_any(&["p2", "p3"]);
    assert_eq!(declared.outcome(), proto::Outcome::Done, "{}", declared.answer.reason);
    worker.hook_reports(proto::AgentState::Idle);
    assert!(worker.waiting_on().is_some(), "p3 has not answered");
    assert_eq!(worker.waits_on_senders(), ["p3"]);
}

#[test]
fn a_wait_on_a_pane_ends_when_that_pane_closes() {
    let mut worker = worker_beside(&[("p2", "t2"), ("p3", "t3")]);
    assert_eq!(worker.declares_from("p2").outcome(), proto::Outcome::Done);
    worker.hook_reports(proto::AgentState::Idle);
    assert!(worker.waiting_on().is_some());

    crate::reopen::close(&mut worker.control, "p3");
    assert!(worker.waiting_on().is_some(), "an unrelated pane closing ended the wait");
    crate::reopen::close(&mut worker.control, "p2");
    worker.until_wait_over();
}

#[test]
fn a_wait_on_several_senders_ends_on_a_message_from_any_one_of_them() {
    for answering in ["p2", "p3"] {
        let mut worker = worker_beside(&[("p2", "t2"), ("p3", "t3"), ("p4", "t4")]);
        let declared = worker.declares_from_any(&["p2", "p3"]);
        assert_eq!(declared.outcome(), proto::Outcome::Done, "{}", declared.answer.reason);
        worker.hook_reports(proto::AgentState::Idle);
        assert_eq!(worker.waits_on_senders(), ["p2", "p3"]);
        expect(&mut worker.control, review_from("p4"), proto::Outcome::Done);
        until_some("the unrelated wake", || (!worker.rings_heard().is_empty()).then_some(()));
        worker.hook_reports(proto::AgentState::Working);
        reads(&mut worker);
        worker.hook_reports(proto::AgentState::Idle);
        assert!(worker.waiting_on().is_some(), "p4 is not among the senders");
        expect(&mut worker.control, review_from(answering), proto::Outcome::Done);
        worker.until_wait_over();
    }
}

#[test]
fn a_wait_on_several_senders_is_refused_whole_when_one_cannot_be_found() {
    let mut worker = worker_beside(&[("p2", "t2")]);
    for senders in [&["p2", "missing"][..], &["p2", "p1"], &["p2", ""]] {
        let answer = worker.declares_from_any(senders);
        assert_eq!(
            answer.outcome(),
            proto::Outcome::Refused,
            "{senders:?}: {}",
            answer.answer.reason
        );
        assert_eq!(worker.waiting_on(), None);
    }
}

#[test]
fn a_wait_on_several_senders_outlives_one_closing_and_ends_when_the_last_closes() {
    let mut worker = worker_beside(&[("p2", "t2"), ("p3", "t3")]);
    assert_eq!(worker.declares_from_any(&["p2", "p3"]).outcome(), proto::Outcome::Done);
    worker.hook_reports(proto::AgentState::Idle);
    crate::reopen::close(&mut worker.control, "p2");
    assert!(worker.waiting_on().is_some(), "p3 may still answer");
    assert_eq!(worker.waits_on_senders(), ["p3"]);
    crate::reopen::close(&mut worker.control, "p3");
    worker.until_wait_over();
}

#[test]
fn a_wait_on_several_senders_survives_handoff() {
    let mut worker = Pane::with_an_agent();
    for (pane, tab) in [("p2", "t2"), ("p3", "t3")] {
        make(&mut worker.control, create(pane, in_new_tab(tab)));
        worker.daemon.run_agent(pane);
    }
    assert_eq!(worker.declares_from_any(&["p2", "p3"]).outcome(), proto::Outcome::Done);
    let replaced = worker.daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);
    worker.control = worker.daemon.connect();
    assert_eq!(worker.waits_on_senders(), ["p2", "p3"]);
    worker.hook_reports(proto::AgentState::Idle);
    expect(&mut worker.control, review_from("p3"), proto::Outcome::Done);
    worker.until_wait_over();
}

impl Pane {
    /// Declares a wait on `waiting` that may last `deadline` at most, until `until_exits` exits
    /// when it names a process.
    fn declares_until(
        &mut self,
        waiting: &str,
        until_exits: Option<u32>,
        deadline: Duration,
    ) -> Asked {
        let report = proto::pane_request::Report {
            pane: "p1".to_string(),
            waiting: Some(waiting.to_string()),
            waiting_until_exits: until_exits,
            waiting_deadline_after_ms: Some(u64::try_from(deadline.as_millis()).expect("fits")),
            ..Default::default()
        };
        self.control.ask(pane(proto::pane_request::Request::Report(report)))
    }

    fn wait_episode(&mut self) -> Option<proto::PaneWait> {
        let records = snapshot(&mut self.control).panes;
        records.into_iter().find(|record| record.pane == "p1")?.wait
    }
}

/// A wait declared with a deadline stands past the limit a plain one has, ends when the deadline
/// passes, and wakes the agent with a message saying so.
#[test]
fn a_wait_with_a_deadline_ends_at_it_and_wakes_the_agent() {
    let deadline = LIMIT * 2;
    let mut p1 = Pane::held();
    p1.unwoken_by_its_jobs();
    let asked = p1.declares_until("the subagents", None, deadline);
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    p1.daemon.settle();
    let wait = p1.wait_episode().expect("the wait is on the pane's record");
    assert_eq!(wait.limit_ms, None, "a wait with a deadline has no other limit");
    assert_eq!(
        wait.deadline_ms.map(|deadline_ms| deadline_ms - wait.since_ms),
        Some(u64::try_from(deadline.as_millis()).expect("fits")),
    );

    p1.daemon.advance(deadline.saturating_sub(EXIT_LOOK));
    assert!(p1.waiting_on().is_some(), "it ended before its deadline");
    assert_eq!(p1.rings_heard(), Vec::<String>::new());

    p1.daemon.advance(EXIT_LOOK);
    assert_eq!(p1.waiting_on(), None, "it outlasted its deadline");
    let rings = until_some("the agent to be woken", || {
        Some(p1.rings_heard()).filter(|rings| !rings.is_empty())
    });
    assert!(rings[0].contains("from @muster"), "{rings:?}");
    assert!(!p1.finished_unseen(), "an agent told its wait is over has not finished unseen");
}

/// A deadline belongs to its wait: when the agent's next prompt ends the wait, nothing wakes the
/// agent at the time the deadline would have passed.
#[test]
fn a_deadline_goes_with_a_wait_that_ends_first() {
    let deadline = Duration::from_mins(2);
    let mut p1 = Pane::held();
    p1.hook_reports(proto::AgentState::Working);
    let asked = p1.declares_until("the subagents", None, deadline);
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    p1.hook_reports(proto::AgentState::Idle);
    assert!(p1.waiting_on().is_some());

    p1.hook_reports(proto::AgentState::Working);
    assert_eq!(p1.waiting_on(), None, "the next prompt did not end a wait with only a deadline");
    p1.hook_reports(proto::AgentState::Idle);
    p1.daemon.advance(deadline * 2);
    assert_eq!(p1.rings_heard(), Vec::<String>::new());
}

/// A deadline ends a wait on a process that is still running, and says that it is.
#[test]
fn a_deadline_ends_a_wait_on_a_process_that_has_not_exited() {
    let deadline = Duration::from_secs(30);
    let mut p1 = Pane::held();
    let mut job = job();
    let asked = p1.declares_until("the full gate", Some(job.id()), deadline);
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    p1.hook_reports(proto::AgentState::Working);
    p1.hook_reports(proto::AgentState::Idle);
    assert!(p1.waiting_on().is_some(), "a turn ended a wait on a process");

    p1.daemon.advance(deadline);
    assert_eq!(p1.waiting_on(), None, "it outlasted its deadline");
    p1.until_logged("\"by\":\"deadline\"");
    job.kill().expect("the job is killed");
    job.wait().expect("and reaped");
}

/// A deadline is kept through a handoff as a time of day, so the daemon that takes over ends the
/// wait when the first one would have.
#[test]
fn a_deadline_survives_a_handoff() {
    let deadline = LIMIT * 2;
    let mut p1 = Pane::held();
    let asked = p1.declares_until("the subagents", None, deadline);
    assert_eq!(asked.outcome(), proto::Outcome::Done, "{}", asked.answer.reason);
    let before = p1.wait_episode().and_then(|wait| wait.deadline_ms);
    assert!(before.is_some());

    let answer = p1.daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    p1.control = p1.daemon.connect();
    assert_eq!(p1.wait_episode().and_then(|wait| wait.deadline_ms), before);
    p1.daemon.advance(deadline);
    assert_eq!(p1.waiting_on(), None, "the daemon that took over did not end it");
}

#[test]
fn a_deadline_without_a_wait_or_of_no_time_is_refused() {
    let mut p1 = Pane::held();
    let asked = p1.declares_until("", None, Duration::from_mins(1));
    assert_eq!(asked.outcome(), proto::Outcome::Refused, "{}", asked.answer.reason);
    let asked = p1.declares_until("the subagents", None, Duration::ZERO);
    assert_eq!(asked.outcome(), proto::Outcome::Refused, "{}", asked.answer.reason);
    assert_eq!(p1.waiting_on(), None);
}
