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

#[test]
fn program_status_api_shows_changes_and_handoff_keeps_records_live() {
    let mut daemon = daemon_with(&[("MUSTER_DAEMON_HANDOFF_FAULT", "pause-before-ready")]);
    let mut control =
        terminal(&daemon, "stty -echo; echo ready; while IFS= read -r cmd; do eval \"$cmd\"; done");
    until_text(&mut control, "p1", "ready");
    let mut api = daemon.api();
    api.subscribe(&[api::Topic::Panes]);
    write(
        &daemon,
        concat!(
            "\\033]7501;state=working:app=ci:msg=UnVubmluZw\\007",
            "\\033]7501;state=error:id=build/test:msg=RmFpbGVk\\007",
            "\\033]7501;state=blocked:id=build/review:kind=permission:progress=25\\007",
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
    let unpark = daemon.root().join("report-during-handoff");
    let written = daemon.root().join("report-written");
    assert!(std::process::Command::new("mkfifo").arg(&unpark).status().unwrap().success());
    daemon.type_into(
        "p1",
        &format!(
            r#"echo armed; read release < "{}"; printf '\033]7501;state=done:id=late\007'; echo written > "{}""#,
            unpark.display(),
            written.display(),
        ),
    );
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

    write(&daemon, "\\033[?1049h\\033[!p\\033[?1049l\\033]7501;state=done:id=saved\\007");
    records(
        &mut control,
        &[recorded[0], recorded[1], recorded[2], ("late", State::Done), ("saved", State::Done)],
    );
    write(&daemon, "\\033]133;A\\007");
    records(
        &mut control,
        &[("build/test", State::Error), ("late", State::Done), ("saved", State::Done)],
    );
    write(&daemon, "\\033]7501;state=working:id=build/test:progress=10\\007");
    let replaced = records(
        &mut control,
        &[("late", State::Done), ("saved", State::Done), ("build/test", State::Working)],
    );
    assert!(replaced[2].message.is_empty());
    write(&daemon, "\\033]7501;state=clear:id=build\\007");
    records(&mut control, &[("late", State::Done), ("saved", State::Done)]);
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
             dd bs=1 count={} of={} 2>/dev/null; echo captured",
            muster_harness::stty("raw -echo min 1 time 0"),
            expected.len(),
            path.display()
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
        r#"/bin/dash -c 'printf "\033]7501;state=working\007\033]7501;state=done:id=saved\007\033]7501;state=error:id=failed\007"; read release'"#,
    );
    records(
        &mut control,
        &[("", State::Working), ("saved", State::Done), ("failed", State::Error)],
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
        r#"i=0; while [ "$i" -lt 64 ]; do printf '\033]7501;state=done:id=%s\007' "$i"; i=$((i+1)); done"#,
    );
    let ids: Vec<String> = (0..64).map(|i| i.to_string()).collect();
    let expected: Vec<_> = ids.iter().map(|id| (id.as_str(), State::Done)).collect();
    records(&mut control, &expected);
    write(&daemon, "\\033]7501;state=done:id=0\\007\\033]7501;state=done:id=64\\007");
    let expected: Vec<_> =
        expected[2..].iter().copied().chain([("0", State::Done), ("64", State::Done)]).collect();
    records(&mut control, &expected);
}
