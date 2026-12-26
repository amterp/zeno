use crate::support::*;
use api::event::Event;
use proto::program_status::State;

fn terminal(daemon: &Daemon, command: &str) -> Control {
    let mut control = daemon.connect();
    make(
        &mut control,
        proto::pane_request::Create {
            command: Some(command.to_string()),
            ..create("p1", in_new_tab("t1"))
        },
    );
    control
}

fn write(daemon: &Daemon, sequences: &str) {
    daemon.type_into("p1", &format!("printf '{sequences}'"));
}

fn records(control: &mut Control, expected: &[(&str, State)]) -> Vec<proto::ProgramStatus> {
    until_some(&format!("program status {expected:?}"), || {
        let records =
            snapshot(control).panes.into_iter().find(|pane| pane.pane == "p1")?.program_status;
        records
            .iter()
            .map(|record| (record.id.as_str(), record.state()))
            .eq(expected.iter().copied())
            .then_some(records)
    })
}

/// Waits for the pane's one record to be a running command named `title`. A process that ran before
/// it, as the pane's own `stty` did, can still be on the record when the test looks.
fn running(control: &mut Control, title: &str) -> proto::ProgramStatus {
    let control = std::cell::RefCell::new(control);
    let read = || {
        let panes = snapshot(&mut control.borrow_mut()).panes;
        panes.into_iter().find(|pane| pane.pane == "p1").map(|pane| pane.program_status)
    };
    let mut found = None;
    until(
        &format!("{title:?} to read as the running command"),
        || {
            found = read().and_then(|records| match <[_; 1]>::try_from(records) {
                Ok([record]) => Some(record),
                Err(_) => None,
            });
            found.as_ref().is_some_and(|record| {
                (record.id.as_str(), record.state(), record.title.as_str())
                    == (COMMAND, State::Working, title)
            })
        },
        || format!("the pane's records are {:?}", read()),
    );
    found.expect("the wait found it")
}

#[test]
fn program_status_api_shows_changes_and_handoff_keeps_records_live() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-ready")]);
    let mut control =
        terminal(&daemon, "stty -echo; echo ready; while IFS= read -r cmd; do eval \"$cmd\"; done");
    until_text(&mut control, "p1", "ready");
    let mut api = daemon.api();
    api.subscribe(&[api::Topic::Panes]);
    let unpark = daemon.root().join("report-during-handoff");
    let written = daemon.root().join("report-written");
    assert!(std::process::Command::new("mkfifo").arg(&unpark).status().unwrap().success());
    let initial = concat!(
        "\\033]7501;state=working:app=ci:msg=UnVubmluZw\\007",
        "\\033]7501;state=error:id=build/test:msg=RmFpbGVk\\007",
        "\\033]7501;state=blocked:id=build/review:kind=permission:progress=25\\007",
    );
    daemon.type_into(
        "p1",
        &format!(
            r#"printf '{initial}'; echo armed; read release < "{}"; printf '\033]7501;state=done:id=late\007'; echo written > "{}""#,
            unpark.display(),
            written.display(),
        ),
    );
    let event = api.event_matching("program status to reach the API", |event| {
        matches!(&event.event, Some(Event::PaneChanged(changed))
            if changed.pane.as_ref().is_some_and(|pane| pane.program_status.len() == 3))
    });
    let Some(Event::PaneChanged(changed)) = event.event else { unreachable!() };
    let pane = changed.pane.unwrap();
    assert_eq!(pane.state(), api::PaneState::Unknown);
    assert_eq!(pane.display_state(), api::DisplayState::Blocked);
    assert_eq!(pane.display_state_source(), api::StateSource::Osc7501);
    assert_eq!(pane.display_program_status_id.as_deref(), Some("build/review"));
    let report = &pane.program_status[2];
    assert_eq!(report.app, "ci");
    assert_eq!(report.kind(), api::program_status::Kind::Permission);
    assert_eq!(report.progress_percent, Some(25));
    assert_eq!(report.source(), api::StateSource::Osc7501);

    let recorded =
        [("", State::Working), ("build/test", State::Error), ("build/review", State::Blocked)];
    let before = records(&mut control, &recorded);
    until_text(&mut control, "p1", "armed");
    let replacing = daemon.start_replacing(None);
    daemon.paused();
    std::fs::write(unpark, "release\n").unwrap();
    until_file(&written, "the parked reader's PTY to receive a report");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let mut control = daemon.connect();
    let after =
        records(&mut control, &[recorded[0], recorded[1], recorded[2], ("late", State::Done)]);
    assert_eq!(after[..3], before);
    let mut api = daemon.api();
    let snapshot = api.subscribe(&[api::Topic::Panes]).snapshot().clone();
    assert_eq!(snapshot.panes[0].program_status[..3], pane.program_status);

    write(
        &daemon,
        "\\033[?1049h\\033[!p\\033[?1049l\\033]7501;state=done:id=saved\\007\\033]133;A\\007",
    );
    records(&mut control, &[("saved", State::Done)]);
    write(
        &daemon,
        "\\033]7501;state=error:id=build/test:msg=RmFpbGVk\\007\\033]7501;state=working:id=build/test:progress=10\\007",
    );
    let replaced = records(&mut control, &[("build/test", State::Working)]);
    assert!(replaced[0].message.is_empty());
    write(&daemon, "\\033]7501;state=clear:id=build\\007");
    records(&mut control, &[]);
    write(&daemon, "\\033]7501;state=working:id=build\\007");
    records(&mut control, &[("build", State::Working)]);
    write(&daemon, "\\033c");
    records(&mut control, &[]);
}

#[test]
fn program_status_feature_reply_precedes_primary_device_attributes_on_the_pty() {
    let feature_reply =
        b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x07";
    let expected = [feature_reply.as_slice(), b"\x1b[?62;22;52c"].concat();
    for viewing in [false, true] {
        let daemon = daemon();
        let path = daemon.root().join("replies");
        let command = format!(
            "echo ready; read trigger; {}; printf '\\033]7501;?\\007\\033[c'; \
             {}; echo captured",
            zeno_harness::stty("raw -echo min 1 time 0"),
            zeno_harness::dd(&format!("bs=1 count={}", expected.len()), &path)
        );
        let mut control = terminal(&daemon, &command);
        until_text(&mut control, "p1", "ready");
        let _viewer = viewing.then(|| attached(&daemon, "p1", false));
        daemon.type_into("p1", "query");
        until_text(&mut control, "p1", "captured");
        assert_eq!(std::fs::read(path).unwrap(), expected);
    }
}

#[test]
fn foreground_exit_clears_active_status_without_shell_integration() {
    let daemon = daemon();
    let mut control = terminal(&daemon, "ENV=/dev/null PS1='ready> ' exec /bin/dash -i");
    until_text(&mut control, "p1", "ready>");
    daemon.type_into(
        "p1",
        r#"/bin/dash -c 'printf "\033]7501;state=working\007\033]7501;state=done:id=earlier\007"; read release; printf "\033]7501;state=done:id=saved\007\033]7501;state=error:id=failed\007"'"#,
    );
    // The shell has no integration, so the daemon reads the command from the foreground too.
    records(
        &mut control,
        &[
            ("", State::Working),
            ("earlier", State::Done),
            (proto::COMMAND_STATUS_ID, State::Working),
        ],
    );
    daemon.type_into("p1", "release");
    records(&mut control, &[("saved", State::Done), ("failed", State::Error)]);
}

#[test]
fn shell_integration_ends_a_command_that_exits_in_the_same_output_batch() {
    let daemon = daemon();
    let mut control = terminal(
        &daemon,
        concat!(
            "/bin/dash -c 'printf \"\\033]7501;state=working\\007",
            "\\033]7501;state=done:id=finished\\007\"'; ",
            "printf '\\033]133;D;0\\007'; echo ready; exec cat",
        ),
    );
    until_text(&mut control, "p1", "ready");
    records(&mut control, &[("finished", State::Done)]);
}

#[test]
fn program_status_evicts_the_least_recent_write_at_its_limit() {
    let daemon = daemon();
    let mut control =
        terminal(&daemon, "stty -echo; echo ready; while IFS= read -r cmd; do eval \"$cmd\"; done");
    until_text(&mut control, "p1", "ready");
    daemon.type_into(
        "p1",
        r#"i=0; while [ "$i" -lt 64 ]; do printf '\033]7501;state=done:id=%s\007' "$i"; i=$((i+1)); done; printf '\033]7501;state=done:id=0\007\033]7501;state=done:id=64\007'"#,
    );
    let ids: Vec<String> = (0..64).map(|i| i.to_string()).collect();
    let expected: Vec<_> = ids.iter().map(|id| (id.as_str(), State::Done)).collect();
    let expected: Vec<_> =
        expected[2..].iter().copied().chain([("0", State::Done), ("64", State::Done)]).collect();
    records(&mut control, &expected);
}

const COMMAND: &str = proto::COMMAND_STATUS_ID;
const EVAL_LOOP: &str = "stty -echo; echo ready; while IFS= read -r cmd; do eval \"$cmd\"; done";

/// Has a command's end read done or error once it ran `seconds`, rather than the default.
fn done_after(control: &mut Control, seconds: u32) {
    let shell =
        proto::Shell { command_done_after_seconds: Some(seconds), ..proto::Shell::default() };
    let set = proto::SetShell { shell: Some(shell) };
    expect(control, session(proto::session_request::Request::SetShell(set)), proto::Outcome::Done);
}

fn finished_unseen(control: &mut Control) -> bool {
    snapshot(control).panes.into_iter().find(|pane| pane.pane == "p1").unwrap().finished_unseen
}

const FINISHES: &str = concat!(
    "\\033]7501;state=working:id=build\\007",
    "\\033]7501;state=done:id=build\\007",
    "\\033]7501;state=error:id=test\\007",
    "\\033]7501;state=blocked:id=review\\007",
);
const REPORTED_FINISHES: &[(&str, State)] =
    &[("build", State::Done), ("test", State::Error), ("review", State::Blocked)];

#[test]
fn seeing_or_typing_in_a_shell_clears_only_finished_program_reports() {
    let daemon = daemon();
    let mut control = terminal(&daemon, EVAL_LOOP);
    until_text(&mut control, "p1", "ready");
    write(&daemon, FINISHES);
    records(&mut control, REPORTED_FINISHES);

    let seen = || {
        pane(proto::pane_request::Request::Seen(proto::pane_request::Seen {
            panes: vec!["p1".to_string()],
        }))
    };
    expect(&mut control, seen(), proto::Outcome::Done);
    records(&mut control, &[("review", State::Blocked)]);
    expect(&mut control, seen(), proto::Outcome::AlreadySo);

    write(&daemon, FINISHES);
    records(&mut control, REPORTED_FINISHES);
    daemon.type_into("p1", ":");
    records(&mut control, &[("review", State::Blocked)]);
}

#[test]
fn shell_command_start_clears_earlier_reports_before_reading_the_new_ones() {
    let daemon = daemon();
    let mut control = terminal(&daemon, EVAL_LOOP);
    until_text(&mut control, "p1", "ready");
    write(&daemon, &format!("{FINISHES}\\033]133;C\\007\\033]7501;state=done:id=next\\007"));
    records(
        &mut control,
        &[("review", State::Blocked), ("next", State::Done), (COMMAND, State::Working)],
    );
}

#[test]
fn a_shells_command_reads_working_and_a_long_ones_end_asks_for_the_person() {
    let daemon = daemon();
    let mut control = terminal(&daemon, EVAL_LOOP);
    until_text(&mut control, "p1", "ready");

    write(&daemon, "\\033]133;C;cmdline_url=cargo%%20test\\007");
    let command = running(&mut control, "cargo test");
    assert_eq!(command.source(), proto::StateSource::Osc133);
    write(&daemon, "\\033]133;D;1\\007");
    records(&mut control, &[]);
    assert!(!finished_unseen(&mut control), "a failure quicker than the threshold");

    done_after(&mut control, 0);
    write(&daemon, "\\033]133;C\\007");
    records(&mut control, &[(COMMAND, State::Working)]);
    write(&daemon, "\\033]133;D;0\\007");
    records(&mut control, &[(COMMAND, State::Done)]);
    assert!(finished_unseen(&mut control));
    let mut api = daemon.api();
    let pane = api.subscribe(&[api::Topic::Panes]).snapshot().panes[0].clone();
    assert_eq!(pane.display_state(), api::DisplayState::Done);
    assert_eq!(pane.display_state_source(), api::StateSource::Osc133);
    assert_eq!(pane.display_program_status_id.as_deref(), Some(COMMAND));

    write(&daemon, "\\033]133;C\\007");
    records(&mut control, &[(COMMAND, State::Working)]);
    assert!(!finished_unseen(&mut control), "the next command starts a new turn");
    write(&daemon, "\\033]133;D;2\\007");
    let failed = records(&mut control, &[(COMMAND, State::Error)]);
    assert_eq!(failed[0].message, "exit 2");

    write(&daemon, "\\033]133;C\\007\\033]133;D;130\\007");
    records(&mut control, &[]);
}

#[test]
fn ctrl_c_can_end_a_shell_command_with_a_nonzero_exit_and_no_notice() {
    let daemon = daemon();
    let mut control = terminal(
        &daemon,
        concat!(
            "stty -icanon -echo -isig; echo ready; read start; ",
            "printf '\\033]133;C;cmdline_url=task\\007'; ",
            "dd bs=1 count=1 of=/dev/null 2>/dev/null; ",
            "printf '\\033]133;D;2\\007\\ninterrupted\\n'; exec cat",
        ),
    );
    until_text(&mut control, "p1", "ready");
    done_after(&mut control, 0);
    daemon.type_into("p1", "start");
    running(&mut control, "task");

    let mut input = zeno_harness::Input::connect(daemon.socket_path());
    input.send(
        "p1",
        proto::input_event::Input::Send(proto::input_event::Send {
            keys: vec!["ctrl+c".to_string()],
            ..Default::default()
        }),
    );
    until_text(&mut control, "p1", "interrupted");
    records(&mut control, &[]);
    assert!(!finished_unseen(&mut control));
}

#[test]
fn seeing_a_shell_command_clears_its_finish_and_leaves_other_statuses() {
    let mut daemon = daemon();
    let mut control = terminal(&daemon, EVAL_LOOP);
    until_text(&mut control, "p1", "ready");
    done_after(&mut control, 0);
    let seen = || {
        pane(proto::pane_request::Request::Seen(proto::pane_request::Seen {
            panes: vec!["p1".to_string()],
        }))
    };

    write(&daemon, "\\033]133;C\\007");
    records(&mut control, &[(COMMAND, State::Working)]);
    expect(&mut control, seen(), proto::Outcome::AlreadySo);
    records(&mut control, &[(COMMAND, State::Working)]);

    write(&daemon, "\\033]133;D;2\\007\\033]7501;state=working:id=build\\007");
    records(&mut control, &[("build", State::Working), (COMMAND, State::Error)]);
    assert!(finished_unseen(&mut control));
    expect(&mut control, seen(), proto::Outcome::Done);
    records(&mut control, &[("build", State::Working)]);
    assert!(!finished_unseen(&mut control));

    write(&daemon, "\\033]133;C\\007\\033]133;D;0\\007");
    records(&mut control, &[(COMMAND, State::Done)]);
    assert!(finished_unseen(&mut control));

    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);
    let mut control = daemon.connect();
    records(&mut control, &[(COMMAND, State::Done)]);
    assert!(finished_unseen(&mut control));
    expect(&mut control, seen(), proto::Outcome::Done);
    let replaced = daemon.replace(None);
    assert_eq!(replaced.outcome(), proto::Outcome::Done, "{}", replaced.reason);
    let mut control = daemon.connect();
    records(&mut control, &[]);
    assert!(!finished_unseen(&mut control));
}

#[test]
fn a_command_on_the_alternate_screen_never_reads_working() {
    let daemon = daemon();
    let mut control = terminal(&daemon, EVAL_LOOP);
    until_text(&mut control, "p1", "ready");
    done_after(&mut control, 0);
    write(&daemon, "\\033]133;C;cmdline_url=vim\\007");
    records(&mut control, &[(COMMAND, State::Working)]);
    write(&daemon, "\\033[?1049h");
    records(&mut control, &[]);
    // A program's own report after the end says the end has been read, and read as nothing.
    write(&daemon, "\\033[?1049l\\033]133;D;0\\007\\033]7501;state=done:id=after\\007");
    records(&mut control, &[("after", State::Done)]);
}

/// A program named in `[shell] ignore_commands` - an ssh wrapper, sitting at somebody else's
/// prompt for a whole session - is not shown as the pane's command, from the moment the setting
/// arrives and in a pane already open. A program's own report still shows.
#[test]
fn a_command_named_to_be_ignored_is_not_shown_and_a_programs_report_still_is() {
    let daemon = daemon();
    let mut control = terminal(&daemon, EVAL_LOOP);
    until_text(&mut control, "p1", "ready");
    write(&daemon, "\\033]133;C;cmdline_url=ssh-wrap%%20devenv\\007");
    records(&mut control, &[(COMMAND, State::Working)]);

    let shell = proto::Shell {
        command_done_after_seconds: Some(0),
        ignore_commands: vec!["ssh-wrap".to_string()],
        ..proto::Shell::default()
    };
    let set = proto::SetShell { shell: Some(shell) };
    expect(
        &mut control,
        session(proto::session_request::Request::SetShell(set)),
        proto::Outcome::Done,
    );
    records(&mut control, &[]);
    write(&daemon, "\\033]133;D;0\\007");
    records(&mut control, &[]);
    assert!(!finished_unseen(&mut control), "leaving the session finished nothing");

    write(
        &daemon,
        "\\033]133;C;cmdline_url=ssh-wrap%%20devenv\\007\\033]7501;state=working:id=sync\\007",
    );
    records(&mut control, &[("sync", State::Working)]);
    write(&daemon, "\\033]133;D;0\\007\\033]133;C;cmdline_url=make\\007");
    running(&mut control, "make");
}

#[test]
fn close_confirmation_includes_an_ignored_foreground_program() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("parent", in_new_tab("t1")));
    make(&mut control, helper("helper", "parent", in_new_tab("t2")));
    let set = proto::SetShell {
        shell: Some(proto::Shell {
            ignore_commands: vec!["sleep".to_string()],
            ..Default::default()
        }),
    };
    expect(
        &mut control,
        session(proto::session_request::Request::SetShell(set)),
        proto::Outcome::Done,
    );
    daemon.type_into("helper", "sleep 60");
    until_some("sleep in the foreground without a published state", || {
        let captured = capture(&mut control, "helper");
        (captured.harness.is_none()
            && captured.program_status.is_empty()
            && captured.processes.iter().any(|process| process.name == "sleep"))
        .then_some(())
    });

    close_blocked_by(&mut control, "parent", &[], &["helper"]);
    expect(&mut control, confirmed_close_request("parent", &["helper"]), proto::Outcome::Done);
}

#[test]
fn a_shell_without_integration_has_its_command_read_from_the_foreground() {
    let daemon = daemon();
    let mut control = terminal(&daemon, "ENV=/dev/null PS1='ready> ' exec /bin/dash -i");
    until_text(&mut control, "p1", "ready>");
    done_after(&mut control, 0);
    daemon.type_into("p1", "sleep 1");
    let command = running(&mut control, "sleep");
    assert_eq!(command.source(), proto::StateSource::Process);
    records(&mut control, &[(COMMAND, State::Done)]);
    assert!(finished_unseen(&mut control));
    daemon.type_into("p1", "true");
    records(&mut control, &[]);
    assert!(!finished_unseen(&mut control));
}

/// A shell forks a copy of itself and the copy becomes the command, so a look at the foreground
/// between the two finds the shell's own name.
#[test]
fn a_command_read_before_its_program_started_takes_the_programs_name() {
    let daemon = daemon();
    let mut control = terminal(&daemon, "ENV=/dev/null PS1='ready> ' exec /bin/dash -i");
    until_text(&mut control, "p1", "ready>");
    // Held on a FIFO: a copy just forked can stop at its first read of the terminal.
    let go = daemon.root().join("go");
    assert!(std::process::Command::new("mkfifo").arg(&go).status().unwrap().success());
    daemon.type_into("p1", &format!("(read go < {}; exec sleep 30)", go.display()));
    let forked = running(&mut control, "dash");
    std::fs::write(&go, "go\n").unwrap();
    let started = running(&mut control, "sleep");
    assert_eq!(started.since_ms, forked.since_ms, "the same command all along");
}

/// A pane's own command runs before its shell is interactive, without job control, so it shares
/// the shell's process group rather than leading one.
#[test]
fn a_panes_own_command_is_read_from_the_shells_process_group() {
    let daemon = daemon();
    let mut control = terminal(&daemon, "echo ready; read go; sleep 1");
    until_text(&mut control, "p1", "ready");
    done_after(&mut control, 0);
    daemon.type_into("p1", "go");
    running(&mut control, "sleep");
    records(&mut control, &[(COMMAND, State::Done)]);
}

/// A login shell running a pane's command reads its profile first, as macOS's `/etc/profile`
/// runs `path_helper`. What the profile runs is the shell getting ready, not the command.
#[test]
fn a_run_panes_profile_is_not_read_as_its_command() {
    let daemon = daemon();
    std::fs::write(
        daemon.root().join("home/.profile"),
        "PS1='$ '\n[ -n \"$PROFILED\" ] || { export PROFILED=1; sleep 1; }\n",
    )
    .unwrap();
    let mut control = terminal(&daemon, "echo ready; read go; sleep 1");
    until_some("the pane's command to start", || {
        let pane = snapshot(&mut control).panes.into_iter().find(|pane| pane.pane == "p1")?;
        assert_eq!(pane.program_status, [], "read while the profile ran");
        read_text(&mut control, "p1", 0, 0).text.contains("ready").then_some(())
    });
    done_after(&mut control, 0);
    daemon.type_into("p1", "go");
    running(&mut control, "sleep");
}

/// A profile that defines a `printf` of its own does not swallow the line that says the command
/// has started, which would leave the command unread until somebody typed.
#[test]
fn a_run_panes_command_is_read_whatever_its_profile_calls_printf() {
    let daemon = daemon();
    std::fs::write(daemon.root().join("home/.profile"), "PS1='$ '\nprintf() { :; }\n").unwrap();
    let mut control = terminal(&daemon, "sleep 5");
    running(&mut control, "sleep");
}

/// A daemon that takes the pane over keeps the threshold its settings give, not the default.
#[test]
fn a_handed_over_pane_keeps_its_threshold() {
    let mut daemon = daemon();
    let mut control = terminal(&daemon, EVAL_LOOP);
    until_text(&mut control, "p1", "ready");
    done_after(&mut control, 0);
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    let mut control = daemon.connect();
    write(&daemon, "\\033]133;C\\007\\033]133;D;0\\007");
    records(&mut control, &[(COMMAND, State::Done)]);
}
