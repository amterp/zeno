//! Replacing a running daemon (MIP-3 section 10, Fencil: daemon-live-handoff): every pane goes to
//! the new daemon with its
//! process, its screen and its place, and a handoff that fails anywhere leaves the old daemon
//! serving as it was.

use crate::linked::{self, join, msg_answer, post, read};
use crate::plugins::logged_by;
use crate::support::*;
use proto::input_event::{self, Input as Event};
use proto::{pane_request, session_request, tab_request};
use zeno_harness::Input;

pub(super) fn type_line(input: &mut Input, pane: &str, text: &str) {
    input.send(
        pane,
        Event::Send(input_event::Send {
            text: text.to_string(),
            enter: true,
            ..Default::default()
        }),
    );
}

/// Two panes side by side in a labeled tab, the second zoomed and labeled, each shell having
/// said its pid.
fn two_panes(daemon: &Daemon) -> (Control, Input) {
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    make(&mut control, create("p2", beside("p1", proto::Side::Right)));
    let rename = tab_request::Rename {
        tab: "t1".to_string(),
        label: Some(proto::Label { text: Some("work".to_string()), generation: 3 }),
    };
    expect(&mut control, tab(tab_request::Request::Rename(rename)), proto::Outcome::Done);
    let label = pane_request::Rename { pane: "p2".to_string(), name: Some("B".to_string()) };
    expect(&mut control, pane(pane_request::Request::Rename(label)), proto::Outcome::Done);
    let zoom = pane_request::Zoom { pane: "p2".to_string(), zoomed: true, panes: Vec::new() };
    expect(&mut control, pane(pane_request::Request::Zoom(zoom)), proto::Outcome::Done);
    let mut input = Input::connect(daemon.socket_path());
    for name in ["p1", "p2"] {
        type_line(&mut input, name, "echo pid=$$.");
        until_said(&mut control, name, "pid");
    }
    (control, input)
}

/// What a pane's shell said to `echo <what>=$$.`, once it has said it: its pid.
pub(super) fn until_said(control: &mut Control, name: &str, what: &str) -> String {
    until_some(&format!("{name}'s shell to say its {what}"), || {
        said(&read_text(control, name, 0, 0).text, what)
    })
}

/// The pid in the last `<what>=<pid>.` a pane shows. The command typed to print it shows `$$`
/// there instead, and a prompt may come before it on its line, when the typing arrived first.
fn said(text: &str, what: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        let pid = line.rsplit_once(&format!("{what}="))?.1.strip_suffix('.')?;
        (!pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit())).then(|| pid.to_string())
    })
}

/// Each pane's shell, asked again on whichever daemon serves now, is the one that said `pids`.
fn the_same_shells_answer(daemon: &Daemon, pids: &[String], context: &str) {
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    for (name, pid) in ["p1", "p2"].iter().zip(pids) {
        type_line(&mut input, name, "echo again=$$.");
        assert_eq!(&until_said(&mut control, name, "again"), pid, "{context}: {name}'s shell");
    }
}

fn pids_of_both(control: &mut Control) -> Vec<String> {
    ["p1", "p2"].iter().map(|name| until_said(control, name, "pid")).collect()
}

fn stop_signal(pid: u32) {
    // SAFETY: kill signals one process this test started.
    assert_eq!(unsafe { libc::kill(pid.cast_signed(), libc::SIGTERM) }, 0);
}

fn replaced(daemon: &mut Daemon) {
    let answer = daemon.replace(None);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
}

/// Waits until the daemon logs that it deferred `what` (`"resize"` or `"perform"`) while holding
/// panes for a handoff.
fn until_deferred(daemon: &Daemon, what: &str) {
    let what_field = format!(r#""what":"{what}""#);
    let log = daemon.root().join("daemon.log");
    until(
        &format!("the daemon to defer {what}"),
        || {
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .any(|line| line.contains("daemon.handoff.deferred") && line.contains(&what_field))
        },
        (),
    );
}

/// Kills `pid` on drop if the process is still running, so a timed-out wait never leaks a loop.
struct KillOnDrop(String);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if !process_state(&self.0).is_empty() {
            let _ = std::process::Command::new("kill").args(["-9", &self.0]).status();
        }
    }
}

#[test]
fn every_pane_survives_a_handoff_with_its_process_screen_and_place() {
    let mut daemon = daemon();
    let (mut control, _input) = two_panes(&daemon);
    expect(&mut control, tab_color("t1", Some("red"), 1), proto::Outcome::Done);
    expect(&mut control, pane_color("p2", Some("magenta")), proto::Outcome::Done);
    let quiet = pane_request::Create {
        quiet: true,
        ..helper("p3", "p1", among_helpers("t2", "p1's helpers"))
    };
    make(&mut control, quiet);
    for name in ["p1", "p2", "p3"] {
        until_some(&format!("{name}'s shell to be back at its prompt"), || {
            read_text(&mut control, name, 0, 0).text.trim_end().ends_with('$').then_some(())
        });
    }
    // Settled first: a shell's directory, as the kernel names it, can still be on its way,
    // detection's first pass has yet to say where each pane's state came from, and a program the
    // profile ran reads as a command until the pass after it ended.
    let before = until_some("the pane records to settle", || {
        let first = snapshot(&mut control);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let detected =
            first.panes.iter().all(|pane| pane.state_source() != proto::StateSource::Unspecified);
        let at_rest = first.panes.iter().all(|pane| pane.program_status.is_empty());
        (detected && at_rest && snapshot(&mut control).panes == first.panes).then_some(first)
    });
    let texts: Vec<String> =
        ["p1", "p2"].iter().map(|name| read_text(&mut control, name, 0, 0).text).collect();
    let old = (daemon.pid(), control.welcome().instance);

    replaced(&mut daemon);

    let mut control = daemon.connect();
    assert_ne!((daemon.pid(), control.welcome().instance), old, "a new daemon serves");
    let after = snapshot(&mut control);
    assert_eq!(after.tabs, before.tabs, "every tab's shape, label, zoom and hiding");
    assert_eq!(after.panes, before.panes, "every pane's record");
    for (name, text) in ["p1", "p2"].iter().zip(&texts) {
        assert_eq!(&read_text(&mut control, name, 0, 0).text, text, "{name}'s screen");
    }
    let mut input = Input::connect(daemon.socket_path());
    for (name, text) in ["p1", "p2"].iter().zip(&texts) {
        type_line(&mut input, name, "echo again=$$.");
        let again = until_said(&mut control, name, "again");
        assert_eq!(Some(again), said(text, "pid"), "{name}'s shell");
    }
}

/// A client that lost its connection to a handoff catches up from the new daemon's snapshot, so a
/// change to an agent's context goes with the pane's record.
#[test]
fn a_pane_keeps_its_last_context_change_across_a_handoff() {
    let mut daemon = Daemon::start_detecting();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    let mut report = pane_request::Report {
        pane: "p1".to_string(),
        harness: "claude".to_string(),
        ..Default::default()
    };
    report.context_change_id = Some("boundary-1".to_string());
    report.set_context_change(proto::ContextChangeKind::Compacted);
    let again = report.clone();
    expect(&mut control, pane(pane_request::Request::Report(report)), proto::Outcome::Done);
    let before = crate::persistence::record(&snapshot(&mut control), "p1").context_change.clone();
    assert!(before.is_some());

    replaced(&mut daemon);

    let mut control = daemon.connect();
    let after = crate::persistence::record(&snapshot(&mut control), "p1").context_change.clone();
    assert_eq!(after, before);

    // A hook left waiting across the handoff, reporting the same compaction.
    expect(&mut control, pane(pane_request::Request::Report(again)), proto::Outcome::AlreadySo);
    let after = crate::persistence::record(&snapshot(&mut control), "p1").context_change.clone();
    assert_eq!(after, before);
}

/// Output the program writes while its pane is handed over waits in the PTY for the new daemon:
/// the pane's text holds every line exactly once, across the handoff.
#[test]
fn output_written_during_a_handoff_is_neither_lost_nor_doubled() {
    // As many lines as the scrollback below holds with room to spare, since one trimmed from its
    // top looks like one lost.
    const FLOOD_LINES: usize = 50_000;
    const HELD_LINES: usize = 10_000;
    let pauses = ("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-hold,pause-before-ready");
    let mut daemon = daemon_with(&[pauses]);
    let (mut control, mut input) = two_panes(&daemon);
    let scrollback = proto::SetScrollback { bytes: Some(64 << 20) };
    expect(
        &mut control,
        session(session_request::Request::SetScrollback(scrollback)),
        proto::Outcome::Done,
    );
    // The end's marker quoted, so the line typed, which wraps, never shows it.
    let run = |steps: &str| {
        format!(
            "i=0; p() {{ while [ $i -lt $1 ]; do echo n$i; i=$((i+1)); done; }}; {steps}; echo f'i'n"
        )
    };
    let (held, wrote) = (daemon.root().join("held"), daemon.root().join("wrote"));

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    // p2 stays silent until neither daemon reads it. The few lines before it says so fit in its
    // terminal, which is empty, so it cannot block on them.
    let waits = format!("p 1000; while [ ! -e {} ]; do sleep 0.05; done", held.display());
    let goes_on = format!("p 1010; echo wrote > {}; p {HELD_LINES}", wrote.display());
    type_line(&mut input, "p2", &run(&format!("{waits}; {goes_on}")));
    until_text(&mut control, "p2", "n999\n");
    // The daemon stops reading p1 in the middle of its lines.
    type_line(&mut input, "p1", &run(&format!("p {FLOOD_LINES}")));
    until_text(&mut control, "p1", "n1000\n");
    daemon.resume();

    // It has stopped, and the new one has not begun.
    daemon.paused();
    std::fs::write(&held, "").unwrap();
    until_file(&wrote, "p2 to print while neither daemon reads it");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let mut control = daemon.connect();
    for (name, lines) in [("p1", FLOOD_LINES), ("p2", HELD_LINES)] {
        let text = until_text(&mut control, name, "\nfin\n");
        let numbers: Vec<usize> =
            text.lines().filter_map(|line| line.strip_prefix('n')?.parse().ok()).collect();
        if let Some(at) = numbers.iter().zip(0..).position(|(number, expected)| *number != expected)
        {
            let around = &numbers[at.saturating_sub(3)..(at + 3).min(numbers.len())];
            panic!("{name}: a line lost or doubled across the handoff, at line {at}: {around:?}");
        }
        assert_eq!(numbers.len(), lines, "{name}: the last lines lost or doubled");
    }
}

/// A pane whose program is partway through an escape sequence when it is handed over finishes it
/// on the new daemon rather than printing its tail. The sequence is `CSI 38;5;` and the program
/// ends it only after the handoff, so a terminal rebuilt at ground shows `1mRED`.
#[test]
fn a_program_inside_an_escape_sequence_finishes_it_on_the_new_daemon() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let mut input = Input::connect(daemon.socket_path());
    // The word quoted in the command, so the line typed never shows it.
    type_line(
        &mut input,
        "p1",
        "echo ready=$$.; printf '\\033[38;5;'; read go; printf '1m%s\\033[0m\\n' RE'D'",
    );
    until_said(&mut control, "p1", "ready");

    replaced(&mut daemon);

    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    type_line(&mut input, "p1", "");
    let lines = until_some("the program to finish its sequence", || {
        let text = read_text(&mut control, "p1", 0, 0).text;
        let lines: Vec<String> = text.lines().map(|line| line.trim_end().to_string()).collect();
        lines.iter().any(|line| line.ends_with("RED") && !line.contains("RE'D'")).then_some(lines)
    });
    assert!(
        lines.iter().any(|line| line == "RED"),
        "the color was finished on the new daemon, leaving RED alone on its line: {lines:?}"
    );
}

/// A bridge is told the pane went to another daemon, and attaching there draws the same screen.
#[test]
fn a_bridge_is_detached_as_replaced_and_attaches_again_to_the_same_screen() {
    let mut daemon = daemon();
    let (_control, _input) = two_panes(&daemon);
    let mut stream = attached(&daemon, "p1", false);
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "the replay", true, |surface| surface.replays > 0);
    let drawn = surface.screen();

    replaced(&mut daemon);

    surface.follow(&mut stream, "the detach", true, |surface| surface.detached.is_some());
    assert_eq!(surface.detached, Some(proto::DetachReason::Replaced));
    let mut again = attached(&daemon, "p1", false);
    let mut redrawn = Surface::new(80, 24);
    redrawn.follow(&mut again, "the new daemon's replay", true, |surface| surface.replays > 0);
    assert_eq!(redrawn.screen(), drawn);
}

/// The old daemon exits only once each bridge's detach is written. A bridge that reads a hang-up
/// instead ends rather than attaching again, so a pane's view would end with the handoff; a
/// loaded machine can leave the writer that far behind, which the fault stages every time.
#[test]
fn a_bridge_hears_replaced_even_when_its_detach_is_written_late() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "slow-detach")]);
    let (_control, _input) = two_panes(&daemon);
    let mut stream = attached(&daemon, "p1", false);
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "the replay", true, |surface| surface.replays > 0);

    replaced(&mut daemon);

    surface.follow(&mut stream, "the detach", true, |surface| surface.detached.is_some());
    assert_eq!(surface.detached, Some(proto::DetachReason::Replaced));
}

/// A bridge far behind on output, as one on a slow link under a flood is, still hears REPLACED
/// within the handoff's bound rather than after the megabytes queued ahead of it. The new daemon's
/// replay redraws the pane, so that output is not missed.
#[test]
fn a_bridge_behind_on_output_hears_replaced_within_the_handoff() {
    use proto::stream_message::Message as Streamed;
    let mut daemon = daemon();
    let (_control, mut input) = two_panes(&daemon);
    let mut stream = Stream::connect(daemon.socket_path());
    stream.attach_with_window("p1", None, false, Some(4 << 20));
    // A reader at a quarter of a megabyte a second that never credits, so the window's output
    // queues in the daemon for as long as it takes to read.
    let (outputs, heard) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        loop {
            match stream.next_within(zeno_harness::PATIENCE) {
                Some(Some(Streamed::Output(bytes))) => {
                    let _ = outputs.send(());
                    std::thread::sleep(std::time::Duration::from_micros(bytes.len() as u64 * 4));
                }
                Some(Some(Streamed::Detached(detached))) => return Some(detached.reason()),
                Some(Some(_)) => {}
                Some(None) | None => return None,
            }
        }
    });
    type_line(&mut input, "p1", "head -c 3000000 /dev/zero | base64");
    heard.recv_timeout(zeno_harness::PATIENCE).expect("the flood to reach the bridge");
    // Long enough for the flood to be queued, far shorter than reading it would take.
    std::thread::sleep(std::time::Duration::from_secs(1));

    replaced(&mut daemon);

    let waiting = std::time::Instant::now();
    let reason = reader.join().expect("the reader");
    assert_eq!(
        reason,
        Some(proto::DetachReason::Replaced),
        "the bridge read {reason:?} {:?} after the handoff, with the flood still queued ahead",
        waiting.elapsed()
    );
}

/// A daemon told to say an older version hands over to one that says its own. The override
/// stages an update from that older daemon, and a successor that inherited it would claim to be
/// the daemon it replaced.
#[test]
fn a_successor_says_its_own_version() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_VERSION_SAID", "0.0.1")]);
    assert_eq!(daemon.connect().welcome().daemon_version, "0.0.1");

    replaced(&mut daemon);

    assert_eq!(daemon.connect().welcome().daemon_version, env!("CARGO_PKG_VERSION"));
}

/// A subscriber hears that the daemon was replaced, then its connection ends: it connects again
/// and starts from a snapshot of the new daemon.
#[test]
fn a_subscriber_hears_replaced_and_then_its_connection_ends() {
    let mut daemon = daemon();
    let (_control, _input) = two_panes(&daemon);
    let mut watcher = daemon.connect();
    expect(&mut watcher, subscribe_request(), proto::Outcome::Done);

    replaced(&mut daemon);

    // Whatever the panes published before the handoff may come first.
    let events = events_until(&mut watcher, "replaced", |events| {
        events.last().is_some_and(|event| named(event).starts_with("replaced:"))
    });
    let Some(proto::event::Event::Replaced(replaced)) = &events.last().unwrap().event else {
        unreachable!()
    };
    assert_eq!(replaced.daemon_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(replaced.pid, daemon.pid());
    let waiting = std::time::Instant::now();
    assert_eq!(watcher.next_message(zeno_harness::PATIENCE), None, "nothing after it");
    assert!(waiting.elapsed() < zeno_harness::PATIENCE, "the connection ended");
}

/// The new daemon learns a pane's process ended from its terminal closing, and whoever adopted
/// the process when the old daemon exited reaps it.
#[test]
fn a_pane_whose_shell_exits_after_a_handoff_closes_and_its_process_is_reaped() {
    let mut daemon = daemon();
    let (mut control, _input) = two_panes(&daemon);
    let pid = until_said(&mut control, "p1", "pid");

    replaced(&mut daemon);

    let mut control = daemon.connect();
    expect(&mut control, subscribe_request(), proto::Outcome::Done);
    let mut input = Input::connect(daemon.socket_path());
    type_line(&mut input, "p1", "exit");
    events_until(&mut control, "p1 to close", |events| {
        names(events).iter().any(|name| name.starts_with("pane_closed:p1"))
    });
    until_some("the shell to be reaped", || process_state(&pid).is_empty().then_some(()));
    assert_eq!(tab_shape(&mut control, "t1"), "p2");
}

/// The log's file holds the old daemon's records up to its commit, then the new one's from its
/// first, with the old daemon's post-commit records written by the new daemon as one contiguous
/// block immediately followed by `daemon.handoff.predecessor_log`: none lost, and never the two
/// daemons interleaved.
#[test]
fn the_log_holds_the_old_daemon_up_to_its_commit_and_then_the_new_one() {
    fn event_of(rec: &serde_json::Value) -> &str {
        rec["event"].as_str().expect("every record has an event")
    }

    let mut daemon = daemon();
    let (_control, _input) = two_panes(&daemon);
    let old = daemon.pid();

    replaced(&mut daemon);
    let new = daemon.pid();

    let log = until_some("the new daemon's records and predecessor log", || {
        let log = std::fs::read_to_string(daemon.root().join("daemon.log")).ok()?;
        (log.contains("daemon.handoff.serving") && log.contains("daemon.handoff.predecessor_log"))
            .then_some(log)
    });
    let records: Vec<serde_json::Value> = log
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("invalid JSON line {line:?}: {error}"))
        })
        .collect();
    let pid_of = |rec: &serde_json::Value| {
        u32::try_from(rec["pid"].as_u64().expect("every record has a pid")).unwrap()
    };

    let first_new = records.iter().position(|rec| pid_of(rec) == new).expect("the new daemon's");
    let (before, after) = records.split_at(first_new);
    assert!(before.iter().all(|rec| pid_of(rec) == old), "only the old daemon before:\n{log}");
    assert_eq!(before.first().map(event_of), Some("daemon.started"));
    assert_eq!(before.last().map(event_of), Some("daemon.handoff.committed"));

    assert_eq!(
        after.first().map(event_of),
        Some("daemon.handoff.taking_over"),
        "the new daemon's records from its first, kept until the commit"
    );
    assert!(
        after.iter().any(|rec| pid_of(rec) == new && event_of(rec) == "daemon.handoff.serving")
    );

    // The old daemon's post-commit records sit in `after` as one contiguous block ending with
    // `daemon.handoff.done`, immediately followed by the successor's `predecessor_log` marker.
    let first_trailing = after
        .iter()
        .position(|rec| pid_of(rec) == old)
        .unwrap_or_else(|| panic!("old daemon's post-commit records missing:\n{log}"));
    let last_trailing = after.iter().rposition(|rec| pid_of(rec) == old).unwrap();
    let trailing = &after[first_trailing..=last_trailing];
    assert!(
        trailing.iter().all(|rec| pid_of(rec) == old),
        "old daemon's post-commit records were interleaved with the new daemon's:\n{log}"
    );
    assert_eq!(trailing.last().map(event_of), Some("daemon.handoff.done"));

    let marker = after
        .get(last_trailing + 1)
        .unwrap_or_else(|| panic!("missing predecessor_log marker after trailing block:\n{log}"));
    assert_eq!(pid_of(marker), new, "marker belongs to the successor:\n{marker}");
    assert_eq!(event_of(marker), "daemon.handoff.predecessor_log");
    assert_eq!(marker["from_pid"].as_str(), Some(old.to_string().as_str()));
    assert_eq!(marker["records"].as_str(), Some(trailing.len().to_string().as_str()));

    assert!(
        after[..first_trailing].iter().all(|rec| pid_of(rec) == new),
        "only the new daemon before the trailing block:\n{log}"
    );
    assert!(
        after[last_trailing + 1..].iter().all(|rec| pid_of(rec) == new),
        "only the new daemon after the trailing block:\n{log}"
    );
}

/// A connection made while the old daemon has stopped accepting waits for whichever daemon
/// serves next: the new one, once the handoff succeeds.
#[test]
fn a_connection_made_during_a_handoff_is_served_by_the_new_daemon() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-ready")]);
    let (_control, _input) = two_panes(&daemon);

    let replacing = daemon.start_replacing(None);
    let new = daemon.paused();
    let socket = daemon.socket_path().to_path_buf();
    let (entered, ready) = std::sync::mpsc::channel();
    let waiting = std::thread::spawn(move || {
        let _ = entered.send(());
        Control::connect(&socket).welcome().pid
    });
    ready.recv_timeout(zeno_harness::PATIENCE).expect("connector thread started");
    // The kernel listener backlog emits no event; wait briefly so connect() is queued before resume.
    std::thread::sleep(std::time::Duration::from_millis(200));
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    assert_eq!(waiting.join().unwrap().cast_signed(), new);
}

/// The new daemon writes the state file from when it serves.
#[test]
fn what_changes_after_a_handoff_is_saved_by_the_new_daemon() {
    let mut daemon = daemon();
    let (_control, _input) = two_panes(&daemon);

    replaced(&mut daemon);

    let mut control = daemon.connect();
    let rename = tab_request::Rename {
        tab: "t1".to_string(),
        label: Some(proto::Label { text: Some("renamed".to_string()), generation: 4 }),
    };
    expect(&mut control, tab(tab_request::Request::Rename(rename)), proto::Outcome::Done);
    until_some("the rename to be saved", || {
        let saved = std::fs::read_to_string(daemon.root().join("daemon.state.json")).ok()?;
        saved.contains("renamed").then_some(())
    });
}

/// After a refused handoff the old daemon serves as before: the same instance, its panes
/// echoing, and a new pane made.
pub(super) fn still_serving(daemon: &Daemon, instance: u64) {
    let mut control = daemon.connect();
    assert_eq!(control.welcome().instance, instance, "the same daemon");
    let mut input = Input::connect(daemon.socket_path());
    type_line(&mut input, "p1", "echo still-here");
    until_text(&mut control, "p1", "still-here\n");
    make(&mut control, create("p3", in_new_tab("t2")));
    until_text(&mut control, "p3", "$");
}

fn refused(daemon: &mut Daemon, program: Option<&std::path::Path>) -> String {
    let answer = daemon.replace(program);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);
    answer.reason
}

#[test]
fn a_program_that_is_not_there_is_refused_and_the_daemon_goes_on() {
    let mut daemon = daemon();
    let (control, _input) = two_panes(&daemon);
    let reason = refused(&mut daemon, Some(std::path::Path::new("/nonexistent/zeno-daemon")));
    assert!(reason.contains("could not start it"), "{reason}");
    still_serving(&daemon, control.welcome().instance);
}

/// A program is run once with `--version` before any pane is touched, and one that does not
/// answer in time, or answers with a failure, is refused there.
///
/// Only the program that never answers is given the one second the `short-launch` fault allows:
/// one that fails answers at once, and a loaded machine taking more than a second to run it would
/// turn its refusal into a timeout. Each is bounded well short of what waiting would have cost -
/// the slow one's own sleep, the other's full patience - which is what says it was refused there.
#[test]
fn a_program_that_does_not_answer_its_version_is_refused_before_anything_is_touched() {
    struct Case {
        name: &'static str,
        body: &'static str,
        said: &'static str,
        faults: &'static [(&'static str, &'static str)],
        within: std::time::Duration,
    }
    let scripts = std::env::temp_dir().join(format!("zeno-launch-{}", std::process::id()));
    std::fs::create_dir_all(&scripts).unwrap();
    let cases = [
        Case {
            name: "slow",
            body: "exec sleep 30",
            said: "did not answer --version within 1 s",
            faults: &[("ZENO_DAEMON_HANDOFF_FAULT", "short-launch")],
            within: std::time::Duration::from_secs(20),
        },
        Case {
            name: "failing",
            body: "exit 3",
            said: "answered --version with exit status: 3",
            faults: &[],
            within: zeno_daemon_proto::launch::LAUNCH_PATIENCE,
        },
    ];
    for Case { name, body, said, faults, within } in cases {
        let program = scripts.join(name);
        zeno_harness::write_script(&program, &format!("{body}\n"));
        let mut daemon = daemon_with(faults);
        let (control, _input) = two_panes(&daemon);
        let asked = std::time::Instant::now();
        let reason = refused(&mut daemon, Some(&program));
        assert!(reason.contains(said), "{name}: {reason}");
        assert!(asked.elapsed() < within, "{name}: waited {:?}", asked.elapsed());
        still_serving(&daemon, control.welcome().instance);
    }
    let _ = std::fs::remove_dir_all(&scripts);
}

/// A stand-in for a new daemon that, asked its `--version`, says so and waits to be let go, then
/// exits with `status`: a first run of a new binary that takes as long as a test needs.
pub(super) struct HeldAtVersion {
    scripts: std::path::PathBuf,
    pub(super) program: std::path::PathBuf,
}

impl HeldAtVersion {
    pub(super) fn new(name: &str, status: u8) -> HeldAtVersion {
        let scripts = std::env::temp_dir().join(format!("zeno-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&scripts).unwrap();
        let program = scripts.join("zeno-daemon");
        let script = format!(
            // Bounded, so a test that fails before it lets go leaves nothing running.
            "touch '{}'\nn=0\nwhile [ ! -e '{}' ] && [ $n -lt 600 ]; do\n\
             sleep 0.05; n=$((n + 1))\ndone\nexit {status}\n",
            scripts.join("asked").display(),
            scripts.join("go").display()
        );
        zeno_harness::write_script(&program, &script);
        HeldAtVersion { scripts, program }
    }

    pub(super) fn until_asked(&self) {
        let asked = self.scripts.join("asked");
        until_some("the program to be asked its --version", || asked.exists().then_some(()));
    }

    pub(super) fn let_go(&self) {
        std::fs::write(self.scripts.join("go"), "").unwrap();
    }
}

impl Drop for HeldAtVersion {
    fn drop(&mut self) {
        self.let_go();
        let _ = std::fs::remove_dir_all(&self.scripts);
    }
}

/// The first run of a new binary can take seconds on macOS, and the daemon goes on serving
/// while it waits for the program's `--version`: changes are refused only once the panes are
/// being handed over.
#[test]
fn the_daemon_goes_on_taking_changes_while_it_waits_for_the_version() {
    let held = HeldAtVersion::new("waiting", 1);
    let mut daemon = daemon();
    let (mut control, _input) = two_panes(&daemon);

    let replacing = daemon.start_replacing(Some(&held.program));
    held.until_asked();
    let label = pane_request::Rename { pane: "p1".to_string(), name: Some("A".to_string()) };
    expect(&mut control, pane(pane_request::Request::Rename(label)), proto::Outcome::Done);
    make(&mut control, create("p4", in_new_tab("t4")));
    join(&mut control, &linked::named("builder"), "builder", "review");
    expect(
        &mut control,
        post(&linked::named("builder"), None, &[], "parsed"),
        proto::Outcome::Done,
    );
    held.let_go();
    let answer = daemon.finish_replacing(replacing);

    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);
    assert!(answer.reason.contains("exit status: 1"), "{}", answer.reason);
    still_serving(&daemon, control.welcome().instance);
}

/// A post the old daemon takes while it replaces itself is in the store the new one reads.
#[test]
fn a_post_taken_while_a_handoff_is_under_way_is_read_from_the_new_daemon() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-freeze")]);
    let (builder, critic) = (linked::named("builder"), linked::named("critic"));
    let mut control = daemon.connect();
    join(&mut control, &builder, "builder", "review");
    join(&mut control, &critic, "critic", "review");

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    expect(&mut control, post(&builder, None, &[], "parsed"), proto::Outcome::Done);
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    let (messages, _) = read(&mut daemon.connect(), &critic);
    assert_eq!(messages, ["review builder: parsed"]);
}

/// Nothing has been handed over while the program is asked its version, so a stop signal then
/// stops the daemon as at any other time. The request is never answered: the daemon has gone.
#[test]
fn a_stop_signal_while_the_version_is_asked_stops_the_daemon_at_once() {
    let held = HeldAtVersion::new("stopping", 1);
    let mut daemon = daemon();
    let (mut control, _input) = two_panes(&daemon);
    let pids = pids_of_both(&mut control);

    let replacing = daemon.start_replacing(Some(&held.program));
    held.until_asked();
    stop_signal(daemon.pid());
    until_some("the panes' shells to end", || {
        pids.iter()
            .all(|pid| {
                let state = process_state(pid);
                state.is_empty() || state.starts_with('Z')
            })
            .then_some(())
    });
    daemon.wait_for_exit();
    assert!(!daemon.socket_path().exists(), "a daemon that stopped removes its socket");
    held.let_go();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.reason, "the daemon hung up without answering");
}

/// A replace asked while another is under way is refused, and says so: nothing failed, and the
/// handoff under way goes on, still refusing the posts its new daemon would never read.
#[test]
fn a_replace_asked_during_another_is_refused_as_such_and_the_first_goes_on() {
    let held = HeldAtVersion::new("second", 0);
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-hold")]);
    let (mut control, _input) = two_panes(&daemon);
    let pids = pids_of_both(&mut control);
    join(&mut control, &linked::named("builder"), "builder", "review");

    let second = daemon.start_replacing(Some(&held.program));
    held.until_asked();
    let first = daemon.start_replacing(None);
    daemon.paused();
    held.let_go();
    let refused = daemon.finish_replacing(second);
    assert_eq!(refused.outcome(), proto::Outcome::Refused, "{}", refused.reason);
    assert!(refused.reason.contains("already being replaced"), "{}", refused.reason);
    let lost = post(&linked::named("builder"), None, &[], "parsed");
    let posted = expect(&mut control, lost, proto::Outcome::Refused);
    assert_eq!(msg_answer(&posted).refusal, "handing_over");
    daemon.resume();
    let answer = daemon.finish_replacing(first);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    the_same_shells_answer(&daemon, &pids, "after the first handoff");

    let log = written(&daemon.root().join("daemon.log"));
    let line = log.lines().find(|line| line.contains("already being replaced")).expect("logged");
    assert!(line.contains("daemon.handoff.refused"), "not logged as refused: {line}");
}

/// The program asked its version gets none of the daemon's descriptors, as the successor does
/// not: now that panes are made while it runs, one could be forked from between a terminal's
/// opening and its close-on-exec. A descriptor the daemon holds without the flag stands in.
#[test]
fn the_program_asked_its_version_holds_none_of_the_daemons_descriptors() {
    let scripts = std::env::temp_dir().join(format!("zeno-sealed-{}", std::process::id()));
    std::fs::create_dir_all(&scripts).unwrap();
    let (program, out) = (scripts.join("zeno-daemon"), scripts.join("fds"));
    let probe = std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/handoff-version-probe"
    ));
    zeno_harness::link_or_copy_executable(probe, &program);
    let mut daemon = daemon_holding(9);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));

    refused(&mut daemon, Some(&program));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "end\n");
    let _ = std::fs::remove_dir_all(&scripts);
}

/// What the daemon's log says to look at for the handoff that failed.
pub(super) fn checked_after_failure(daemon: &Daemon) -> String {
    let logged = logged_by(daemon, None);
    let failed = logged.iter().rfind(|record| record["event"] == "daemon.handoff.failed");
    failed.expect("the failure was logged")["check"].as_str().unwrap().to_string()
}

/// A new daemon that fails at each step of a handoff costs nothing.
#[test]
fn a_new_daemon_that_refuses_or_dies_at_any_step_leaves_the_old_one_serving() {
    for (fault, said) in [
        ("refuse", "ZENO_DAEMON_HANDOFF_FAULT=refuse"),
        ("exit-before-ready", "hung up before ready"),
        ("exit-after-commit", "hung up before serving"),
    ] {
        let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", fault)]);
        let (control, _input) = two_panes(&daemon);
        let reason = refused(&mut daemon, None);
        assert!(reason.contains(said), "{fault}: {reason}");
        still_serving(&daemon, control.welcome().instance);
        let check = checked_after_failure(&daemon);
        assert!(check.starts_with("the new daemon"), "{fault}: {check}");
        let resumed = logged_by(&daemon, Some(daemon.pid().cast_signed()))
            .into_iter()
            .any(|record| record["event"] == "daemon.handoff.resumed");
        assert!(resumed, "{fault}: the old daemon did not log that it resumed serving");
    }
}

/// The harness says what the daemon answered, rather than that it waited a minute.
#[test]
#[should_panic(expected = "the handoff ended without pausing: Refused")]
fn a_test_waiting_for_a_handoff_to_pause_fails_when_the_handoff_is_refused() {
    let fault = ("ZENO_DAEMON_HANDOFF_FAULT", "refuse,pause-before-ready");
    let mut daemon = daemon_with(&[fault]);
    let _replacing = daemon.start_replacing(None);
    daemon.paused();
}

/// Copies of the daemon beside the build's own directory, as deep: a debug build on macOS finds
/// libghostty-vt by a path relative to itself.
fn copies_of_the_daemon(names: [&str; 2]) -> [std::path::PathBuf; 2] {
    let built = std::path::Path::new(env!("CARGO_BIN_EXE_zeno-daemon"));
    let target = built.parent().and_then(std::path::Path::parent).unwrap();
    names.map(|name| {
        let path =
            target.join(format!("handoff-{}-{name}", std::process::id())).join("zeno-daemon");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::copy(built, &path).unwrap();
        path
    })
}

/// A new daemon that dies after pointing the link at itself leaves it pointing back at the old
/// daemon, which goes on serving.
#[test]
fn a_failed_handoff_points_the_link_back_at_the_old_daemon() {
    let [old, new] = copies_of_the_daemon(["link-old", "link-new"]);
    let expected = std::fs::canonicalize(&old).unwrap();
    let mut daemon =
        Daemon::start_with(&old, &[("ZENO_DAEMON_HANDOFF_FAULT", "exit-after-commit")]);
    let link = daemon.root().join("daemon.zeno-daemon");
    assert_eq!(std::fs::canonicalize(std::fs::read_link(&link).unwrap()).unwrap(), expected);

    let answer = daemon.replace(Some(&new));
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);

    assert_eq!(std::fs::canonicalize(std::fs::read_link(&link).unwrap()).unwrap(), expected);
    drop(daemon);
    for copy in [old, new] {
        let _ = std::fs::remove_dir_all(copy.parent().unwrap());
    }
}

/// A pane names its daemon through a link beside the socket, which the daemon taking over points
/// at itself: a pane started before a handoff to a daemon elsewhere still reaches its daemon
/// once the old one's copy is gone, as an upgrade leaves it.
#[test]
fn a_pane_reaches_its_daemon_through_zeno_daemon_after_the_old_copy_is_gone() {
    let [old, new] = copies_of_the_daemon(["old", "new"]);
    let mut daemon = Daemon::start(&old);
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));

    let answer = daemon.replace(Some(&new));
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);
    std::fs::remove_dir_all(old.parent().unwrap()).unwrap();

    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    type_line(&mut input, "p1", "\"$ZENO_DAEMON\" report --model Linked && echo reported");
    until_text(&mut control, "p1", "\nreported");
    let record = snapshot(&mut control).panes.into_iter().find(|record| record.pane == "p1");
    let model = record.and_then(|record| record.facts).and_then(|facts| facts.model);
    assert_eq!(model.as_deref(), Some("Linked"));
    drop(daemon);
    let _ = std::fs::remove_dir_all(new.parent().unwrap());
}

/// A stop signal to the daemon handing over, at any step of a handoff, ends no pane: the handoff
/// finishes, and the old daemon exits touching nothing the new one now serves.
#[test]
fn a_stop_signal_during_a_handoff_ends_no_pane_whichever_step_it_lands_at() {
    for step in ["after-accept", "before-ready", "before-serving", "after-serving"] {
        let fault = format!("pause-{step}");
        let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", &fault)]);
        let (mut control, _input) = two_panes(&daemon);
        let pids = pids_of_both(&mut control);
        let old = daemon.pid();

        let replacing = daemon.start_replacing(None);
        daemon.paused();
        stop_signal(old);
        // Long enough for a daemon that acts on the signal at once to have hung its panes up.
        std::thread::sleep(std::time::Duration::from_millis(300));
        daemon.resume();
        let answer = daemon.finish_replacing(replacing);

        assert_eq!(answer.outcome(), proto::Outcome::Done, "{step}: {}", answer.reason);
        assert_ne!(daemon.pid(), old, "{step}: the new daemon serves");
        assert!(daemon.socket_path().exists(), "{step}: the socket is still there");
        the_same_shells_answer(&daemon, &pids, step);
    }
}

/// A stop signal during a failed handoff waits until the old daemon sends the refusal.
#[test]
fn a_stop_signal_during_a_handoff_that_fails_stops_the_daemon_after_it() {
    let mut daemon = daemon_with(&[(
        "ZENO_DAEMON_HANDOFF_FAULT",
        "pause-before-ready,exit-before-ready,pause-before-refusal",
    )]);
    let (mut control, _input) = two_panes(&daemon);
    let pids = pids_of_both(&mut control);
    let mut log = following(&daemon);
    let old = daemon.pid();

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    stop_signal(old);
    let deferred = log.logged_until("daemon.stop.deferred", zeno_harness::PATIENCE);
    assert!(deferred.iter().any(|line| line.line.contains("daemon.stop.deferred")));
    daemon.resume();

    assert_eq!(daemon.paused(), old.cast_signed(), "the old daemon has a refusal to send");
    expect(
        &mut control,
        session(session_request::Request::Stop(session_request::Stop {})),
        proto::Outcome::Refused,
    );
    let state = process_state(&pids[0]);
    assert!(!state.is_empty() && !state.starts_with('Z'), "the stop waits for the refusal");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);

    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);
    daemon.wait_for_exit();
    assert!(!daemon.socket_path().exists(), "a stopped daemon removes its socket");
    for pid in &pids {
        until_some("the pane's shell to end", || process_state(pid).is_empty().then_some(()));
    }
}

#[test]
fn a_refused_stop_leaves_the_daemon_serving_after_a_failed_handoff() {
    let mut daemon =
        daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "exit-before-ready,pause-before-refusal")]);
    let (mut control, _input) = two_panes(&daemon);
    let pids = pids_of_both(&mut control);
    let old = daemon.pid();

    let replacing = daemon.start_replacing(None);
    assert_eq!(daemon.paused(), old.cast_signed(), "the old daemon has a refusal to send");
    expect(
        &mut control,
        session(session_request::Request::Stop(session_request::Stop {})),
        proto::Outcome::Refused,
    );
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);

    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);
    assert_eq!(snapshot(&mut control).panes.len(), pids.len());
    the_same_shells_answer(&daemon, &pids, "after the stop was refused");
}

/// A new daemon whose predecessor dies after the commit keeps serving: it holds every pane by
/// then, and nothing but it could.
#[test]
fn a_new_daemon_keeps_serving_when_the_old_one_dies_after_the_commit() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-serving")]);
    let (mut control, _input) = two_panes(&daemon);
    let pids = pids_of_both(&mut control);
    let old = daemon.pid();

    let replacing = daemon.start_replacing(None);
    let new = daemon.paused();
    // SAFETY: kill signals one process this test started.
    unsafe { libc::kill(old.cast_signed(), libc::SIGKILL) };
    let answer = daemon.finish_replacing(replacing);
    assert_ne!(answer.outcome(), proto::Outcome::Done);
    daemon.served_by(new);
    daemon.resume();

    let welcomed = daemon.connect().welcome().pid;
    assert_eq!(welcomed.cast_signed(), new, "the new daemon serves");
    the_same_shells_answer(&daemon, &pids, "after the old daemon died");
}

/// A daemon that saves nothing over its state file, because the file is a newer daemon's, hands
/// that on: the new daemon saves nothing over it either.
#[test]
fn a_new_daemon_saves_nothing_where_the_old_one_would_not() {
    let mut daemon = daemon();
    stop_signal(daemon.pid());
    daemon.wait_for_exit();
    let file = daemon.root().join("daemon.state.json");
    let newer = b"{\"version\": 999, \"tabs\": \"in a shape this daemon has never seen\"}";
    std::fs::write(&file, newer).unwrap();
    daemon.restart();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));

    replaced(&mut daemon);

    let mut control = daemon.connect();
    make(&mut control, create("p2", in_new_tab("t2")));
    // Past the persister's debounce.
    std::thread::sleep(std::time::Duration::from_secs(2));
    let now = std::fs::read(&file).unwrap();
    assert_eq!(String::from_utf8_lossy(&now), String::from_utf8_lossy(newer), "the file changed");
}

/// What `stty size` says in `name`, asked fresh.
fn tty_size(daemon: &Daemon, name: &str, ask: &str) -> String {
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    type_line(&mut input, name, &format!("echo {ask}=$(stty size | tr ' ' x)."));
    until_some(&format!("{name} to say its size"), || {
        let text = read_text(&mut control, name, 0, 0).text;
        text.lines().rev().find_map(|line| {
            let size = line.rsplit_once(&format!("{ask}="))?.1.strip_suffix('.')?;
            let digits = size.split_once('x')?;
            let numeric = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
            (numeric(digits.0) && numeric(digits.1)).then(|| size.to_string())
        })
    })
}

fn bigger() -> proto::Grid {
    proto::Grid { cols: 100, rows: 30, width_px: 0, height_px: 0 }
}

/// A bridge that resizes its pane while a handoff runs changes nothing yet: the pane the new
/// daemon takes has the size its terminal was rebuilt at, and the bridge, told REPLACED,
/// attaches again with its size.
#[test]
fn a_resize_during_a_handoff_waits_and_is_dropped_when_it_succeeds() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-ready")]);
    let (_control, _input) = two_panes(&daemon);
    let before = tty_size(&daemon, "p1", "before");
    let mut stream = attached(&daemon, "p1", false);

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    stream.resize(bigger());
    until_deferred(&daemon, "resize");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    assert_eq!(tty_size(&daemon, "p1", "after"), before);
}

/// A report queued as the last reader parks is applied under the session's lock, so the
/// handoff waits for it without holding that lock. Holding it, the handoff would wait until it
/// gave up.
#[test]
fn a_report_queued_as_the_readers_stop_does_not_stall_the_handoff() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "report-before-settle")]);
    let (_control, _input) = two_panes(&daemon);

    replaced(&mut daemon);
}

/// A pane whose shell exits once the handoff is under way is gone from the old daemon's tabs,
/// so it cannot be handed over in its place: the handoff fails, and the old daemon goes on.
#[test]
fn a_pane_that_ends_during_a_handoff_fails_it() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-hold")]);
    let (mut control, _input) = two_panes(&daemon);
    let pid: i32 = pids_of_both(&mut control)[1].parse().unwrap();
    let instance = control.welcome().instance;

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    // SAFETY: kill signals the shell of a pane this test made.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    until("p2 to end", || !snapshot(&mut control).panes.iter().any(|pane| pane.pane == "p2"), ());
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);

    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);
    assert!(answer.reason.contains("p2"), "{}", answer.reason);
    still_serving(&daemon, instance);
}

/// The same resize, when the handoff fails, takes effect once the old daemon goes on.
#[test]
fn a_resize_during_a_handoff_that_fails_takes_effect_after_it() {
    let mut daemon =
        daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-ready,exit-before-ready")]);
    let (_control, _input) = two_panes(&daemon);
    let mut stream = attached(&daemon, "p1", false);

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    stream.resize(bigger());
    until_deferred(&daemon, "resize");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);

    assert_eq!(tty_size(&daemon, "p1", "after"), "30x100");
}

fn clear_screen(input: &mut Input, pane: &str) {
    let clear = input_event::perform::Action::ClearScreen(input_event::perform::ClearScreen {});
    input.send(
        pane,
        Event::Perform(input_event::Perform { action: Some(clear), ..Default::default() }),
    );
}

/// A pane with history, attached to a surface that has drawn it.
fn drawn_with_history(daemon: &Daemon, input: &mut Input) -> (Stream, Surface) {
    let mut control = daemon.connect();
    type_line(input, "p1", "seq 1 60");
    until_text(&mut control, "p1", "\n60\n");
    let mut stream = attached(daemon, "p1", false);
    let mut surface = Surface::new(100, 30);
    surface.follow(&mut stream, "the replay", true, |surface| surface.replays > 0);
    (stream, surface)
}

/// clear_screen asked of a pane while it is held waits, as a resize does: its replay may be
/// composed already, and a clear the new daemon never hears of would come back at the next
/// attach. When the handoff succeeds the clear is dropped, and the surface is left as it was.
#[test]
fn clear_screen_during_a_handoff_waits_and_is_dropped_when_it_succeeds() {
    let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-ready")]);
    let (_control, mut input) = two_panes(&daemon);
    let (mut stream, mut surface) = drawn_with_history(&daemon, &mut input);

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    clear_screen(&mut input, "p1");
    until_deferred(&daemon, "perform");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Done, "{}", answer.reason);

    surface.follow(&mut stream, "the detach", true, |surface| surface.detached.is_some());
    assert!(surface.text().contains("\n59\n"), "the surface was not cleared: {}", surface.text());
    let mut control = daemon.connect();
    assert!(read_text(&mut control, "p1", 0, 0).text.contains("\n59\n"), "nor the new terminal");
}

/// The same clear, when the handoff fails, is done once the old daemon goes on.
#[test]
fn clear_screen_during_a_handoff_that_fails_is_done_after_it() {
    let mut daemon =
        daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-ready,exit-before-ready")]);
    let (mut control, mut input) = two_panes(&daemon);
    let (_stream, _surface) = drawn_with_history(&daemon, &mut input);

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    clear_screen(&mut input, "p1");
    until_deferred(&daemon, "perform");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);

    until("the history to go", || !read_text(&mut control, "p1", 0, 0).text.contains("\n59\n"), ());
}

/// On the alternate screen that clear is the key, sent to the program, and it still reaches it
/// when the clear waited out a handoff that failed.
#[test]
fn clear_screen_on_the_alternate_screen_during_a_handoff_that_fails_sends_the_key() {
    const KEY_K: u32 = 30;
    let mut daemon =
        daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", "pause-before-ready,exit-before-ready")]);
    let mut control = daemon.connect();
    let heard = daemon.root().join("heard");
    let script = format!(
        "printf '\\033[?1049hvim'; {}; {}; sleep 30",
        zeno_harness::stty("raw -echo min 1 time 0"),
        zeno_harness::dd("bs=1 count=1", &heard)
    );
    let vim = pane_request::Create { command: Some(script), ..create("p1", in_new_tab("t1")) };
    make(&mut control, vim);
    until_text(&mut control, "p1", "vim");
    let mut input = Input::connect(daemon.socket_path());

    let replacing = daemon.start_replacing(None);
    daemon.paused();
    let clear = input_event::perform::Action::ClearScreen(input_event::perform::ClearScreen {});
    let key = input_event::Key {
        action: proto::KeyAction::Press.into(),
        key: KEY_K,
        text: "k".to_string(),
        unshifted_codepoint: u32::from('k'),
        ..input_event::Key::default()
    };
    input.send("p1", Event::Perform(input_event::Perform { action: Some(clear), key: Some(key) }));
    until_deferred(&daemon, "perform");
    daemon.resume();
    let answer = daemon.finish_replacing(replacing);
    assert_eq!(answer.outcome(), proto::Outcome::Refused, "{}", answer.reason);

    assert_eq!(bytes_in(&heard), b"k", "the program gets the key");
}

/// A new daemon that fails before the commit never wrote the log's file, and what it logged is
/// still there afterwards: the old daemon writes it in, ahead of its own word on the failure.
#[test]
fn a_new_daemon_that_fails_before_the_commit_leaves_its_records_in_the_log() {
    for fault in ["refuse", "exit-before-ready"] {
        let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", fault)]);
        let (_control, _input) = two_panes(&daemon);
        let old = format!("\"pid\":{},", daemon.pid());
        refused(&mut daemon, None);

        let log = written(&daemon.root().join("daemon.log"));
        let taking = log
            .lines()
            .position(|line| line.contains("daemon.handoff.taking_over"))
            .unwrap_or_else(|| panic!("{fault}: the new daemon's records are not in:\n{log}"));
        assert!(!log.lines().nth(taking).unwrap().contains(&old), "{fault}: the new daemon's");
        let failed = log.lines().position(|line| line.contains("daemon.handoff.failed")).unwrap();
        assert!(taking < failed, "{fault}: its records come before the failure");
        assert!(!daemon.root().join("daemon.log.handoff").exists(), "{fault}: nothing left");
    }
}

/// After a successful handoff, what the outgoing daemon logged after Commit - warnings such as
/// `daemon.handoff.perform_dropped` and `daemon.handoff.done` - still reaches `daemon.log`, both
/// over `Handoff.TrailingLogs` and through the fallback path when handing off to an older daemon.
#[test]
fn an_old_daemons_post_commit_warnings_reach_the_log_after_a_successful_handoff() {
    for fault in ["pause-before-ready", "pause-before-ready,accept-1.16"] {
        let mut daemon = daemon_with(&[("ZENO_DAEMON_HANDOFF_FAULT", fault)]);
        let (_control, mut input) = two_panes(&daemon);
        let (_stream, _surface) = drawn_with_history(&daemon, &mut input);
        let old_pid = i64::from(daemon.pid());

        let replacing = daemon.start_replacing(None);
        daemon.paused();
        clear_screen(&mut input, "p1");
        until_deferred(&daemon, "perform");
        daemon.resume();
        let answer = daemon.finish_replacing(replacing);
        assert_eq!(answer.outcome(), proto::Outcome::Done, "{fault}: {}", answer.reason);
        let new_pid = i64::from(daemon.pid());
        assert_ne!(old_pid, new_pid, "{fault}: successor pid");

        // Wait until the successor has logged `daemon.handoff.serving` and the trailing records.
        let need_marker = !fault.contains("accept-1.16");
        let log = until_some("daemon.log to hold serving and trailing records", || {
            let text = std::fs::read_to_string(daemon.root().join("daemon.log")).ok()?;
            let complete = text.contains("daemon.handoff.serving")
                && text.contains("daemon.handoff.done")
                && (!need_marker || text.contains("daemon.handoff.predecessor_log"));
            complete.then_some(text)
        });

        let records: Vec<serde_json::Value> = log
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                serde_json::from_str(line)
                    .unwrap_or_else(|error| panic!("{fault}: invalid JSON line {line:?}: {error}"))
            })
            .collect();
        let find = |pid: i64, event: &str| {
            records
                .iter()
                .position(|rec| {
                    rec["pid"].as_i64() == Some(pid) && rec["event"].as_str() == Some(event)
                })
                .unwrap_or_else(|| {
                    panic!("{fault}: missing ({pid}, {event}) in daemon.log:\n{log}")
                })
        };

        let committed = find(old_pid, "daemon.handoff.committed");
        let taking_over = find(new_pid, "daemon.handoff.taking_over");
        let _serving = find(new_pid, "daemon.handoff.serving");
        let dropped = find(old_pid, "daemon.handoff.perform_dropped");
        let done = find(old_pid, "daemon.handoff.done");

        assert_eq!(
            records[dropped]["level"].as_str(),
            Some("warn"),
            "{fault}: perform_dropped should be logged at warn: {}",
            records[dropped]
        );
        assert!(
            committed < taking_over && taking_over < dropped && dropped < done,
            "{fault}: unexpected order (committed={committed}, taking_over={taking_over}, \
             dropped={dropped}, done={done}) in:\n{log}"
        );
        if !fault.contains("accept-1.16") {
            let marker = find(new_pid, "daemon.handoff.predecessor_log");
            assert!(done < marker, "{fault}: predecessor_log marker should follow done:\n{log}");
            assert_eq!(
                records[marker - 1]["pid"].as_i64(),
                Some(old_pid),
                "{fault}: predecessor_log marker should immediately follow the old daemon's log:\n{log}"
            );
        }
    }
}

/// A pane closed just before a handoff, whose program ignores the hang-up, is still killed: the
/// daemon handing over finishes the kill before it exits.
#[test]
fn a_kill_under_way_at_a_handoff_still_happens() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let deaf = pane_request::Create {
        command: Some("trap '' HUP; echo pid=$$.; while :; do sleep 1; done".to_string()),
        ..create("p9", in_new_tab("t9"))
    };
    make(&mut control, deaf);
    let pid = until_said(&mut control, "p9", "pid");
    let _cleanup = KillOnDrop(pid.clone());
    expect(&mut control, close_request("p9"), proto::Outcome::Done);

    replaced(&mut daemon);

    until(
        "the closed pane's program to be killed",
        || process_state(&pid).is_empty(),
        || format!("still running: {}", process_state(&pid)),
    );
}

/// An adopted pane, closed while its program ignores the hang-up, is killed after the grace as
/// a pane of the new daemon's own would be: its program still leads the session its terminal
/// belongs to, which is what lets the new daemon signal a group it did not start.
#[test]
fn an_adopted_pane_whose_program_ignores_the_hang_up_is_killed_when_closed() {
    let mut daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));
    let deaf = pane_request::Create {
        command: Some("trap '' HUP; echo pid=$$.; while :; do sleep 1; done".to_string()),
        ..create("p9", in_new_tab("t9"))
    };
    make(&mut control, deaf);
    let pid = until_said(&mut control, "p9", "pid");
    let _cleanup = KillOnDrop(pid.clone());

    replaced(&mut daemon);
    let mut control = daemon.connect();
    expect(&mut control, close_request("p9"), proto::Outcome::Done);

    until(
        "the closed adopted pane's program to be killed",
        || process_state(&pid).is_empty(),
        || format!("still running: {}", process_state(&pid)),
    );
}

/// A handoff started while an agent restart is in flight waits for the restart to finish typing
/// its resume line (while keeping unrelated panes responsive and refusing new restarts) so the
/// resumed agent comes up under the new daemon instead of leaving the pane at a bare shell.
#[test]
fn a_handoff_waits_for_an_in_flight_agent_restart_to_finish() {
    let (mut daemon, mut control) = crate::restart::reported(
        &[("ZENO_DAEMON_RESTART_GRACE_MS", "800")],
        "--model opus",
        "s-handoff",
    );
    make(&mut control, create("p2", in_new_tab("t2")));
    daemon.type_into("p1", "stubborn");
    daemon.type_into("p1", "next");
    let home = daemon.root().join("home");
    until_some("stubborn agent to read next", || {
        let heard = std::fs::read_to_string(home.join("fake-agent-heard")).ok()?;
        heard.lines().any(|line| line == "next").then_some(())
    });
    let old_pid = std::fs::read_to_string(home.join("fake-agent-pid")).expect("a pid");

    // Start the restart on a separate control connection so it runs in flight for ~800 ms.
    let mut restarter = daemon.connect();
    let restart_handle = std::thread::spawn(move || {
        let request = pane(pane_request::Request::Restart(pane_request::Restart {
            pane: "p1".to_string(),
            env: std::collections::HashMap::new(),
            refuse_with_draft: false,
        }));
        restarter.ask(request)
    });

    // Wait until the daemon has entered the restart before starting the handoff.
    let log_path = daemon.root().join("daemon.log");
    until_some("daemon.pane.restarting in log", || {
        let text = std::fs::read_to_string(&log_path).ok()?;
        text.contains("daemon.pane.restarting").then_some(())
    });

    // Initiate the handoff while the restart is mid-way.
    let replacing = daemon.start_replacing(None);

    // Wait for both the handoff and the restart to finish.
    let handoff_answer = daemon.finish_replacing(replacing);
    assert_eq!(handoff_answer.outcome(), proto::Outcome::Done, "{}", handoff_answer.reason);
    let restart_answer = restart_handle.join().unwrap();
    assert_eq!(
        restart_answer.answer.outcome(),
        proto::Outcome::Done,
        "{}",
        restart_answer.answer.reason
    );

    // Under the replacement daemon, the resumed agent must have started in session `s-handoff`.
    let new_pid = until_some("resumed agent to write its pid", || {
        std::fs::read_to_string(home.join("fake-agent-pid")).ok().filter(|pid| *pid != old_pid)
    });
    assert_ne!(new_pid, old_pid);
    assert_eq!(
        std::fs::read_to_string(home.join("fake-agent-args")).expect("its arguments").trim(),
        "--model opus --resume s-handoff"
    );
    daemon.until_agent("p1", proto::AgentState::Idle);
}

/// A daemon that has taken over p1 with its agent, `sprocket`, at work, and whose home has lost
/// that harness since: `in_its_place` then lays out what the successor finds there. Nothing is
/// detected until the caller removes the file returned.
fn handed_over_without_its_harness(
    test: &str,
    in_its_place: impl FnOnce(&std::path::Path),
) -> (Daemon, std::path::PathBuf) {
    let hold = std::env::temp_dir().join(format!("zeno-{test}-{}", std::process::id()));
    let environment = [("ZENO_DAEMON_DETECT_HOLD", hold.to_str().unwrap())];
    let mut daemon = Daemon::start_detecting_as("sprocket", &environment);
    make(&mut daemon.connect(), create("p1", in_new_tab("t1")));
    daemon.run_agent("p1");
    daemon.set_agent_state("p1", proto::AgentState::Working);
    // Held, so that only the successor sees the harness gone.
    std::fs::write(&hold, "").unwrap();
    let zeno = daemon.root().join("home/.zeno");
    std::fs::remove_file(zeno.join("agent-detection/sprocket.toml")).unwrap();
    in_its_place(&zeno);
    replaced(&mut daemon);
    (daemon, hold)
}

/// A newer Zeno can ship fewer harnesses than the one before it. A pane still running one that is
/// gone keeps it running, and reads as the command its shell runs rather than as an agent whose
/// state nothing can read any more.
#[test]
fn a_pane_whose_harness_the_successor_does_not_know_reads_as_its_shells_command() {
    let (daemon, hold) = handed_over_without_its_harness("harness-gone", |_| {});
    let mut control = daemon.connect();
    let mut events = daemon.connect();
    events.ask(subscribe_request());
    std::fs::remove_file(&hold).unwrap();

    let p1 = |control: &mut Control| snapshot(control).panes.remove(0);
    until("p1 to have no agent", || p1(&mut control).harness.is_none(), ());
    let now = p1(&mut control);
    assert_eq!(now.agent_state(), proto::AgentState::Unknown);
    assert!(!now.finished_unseen, "an agent nothing reads any more has not finished");
    let command: Vec<_> = now.program_status.iter().map(proto::ProgramStatus::state).collect();
    assert_eq!(command, [proto::program_status::State::Working]);
    let said = events_until(&mut events, "p1's agent to go", |events| {
        changed_panes(events).any(|pane| pane.harness.is_none())
    });
    let idle = changed_panes(&said).any(|pane| pane.agent_state() == proto::AgentState::Idle);
    assert!(!idle, "it read idle on the way");

    daemon.type_into("p1", "quit");
    until(
        "p1's command to end",
        || {
            p1(&mut control)
                .program_status
                .iter()
                .all(|status| status.state() != proto::program_status::State::Working)
        },
        (),
    );
}

/// A harness of the person's own can take the name of one that is gone as an alias. A pane running
/// it is read by those rules from then on.
#[test]
fn a_pane_whose_harness_is_now_an_alias_of_another_reads_as_that_one() {
    let (daemon, hold) = handed_over_without_its_harness("harness-aliased", |zeno| {
        let manifest = zeno_harness::fake_agent_manifest("cog");
        let aliased = manifest.replace("id = \"cog\"", "id = \"cog\"\naliases = [\"sprocket\"]");
        assert_ne!(aliased, manifest);
        let directory = zeno.join("harnesses/cog");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("manifest.toml"), aliased).unwrap();
    });
    let mut events = daemon.connect();
    events.ask(subscribe_request());
    std::fs::remove_file(&hold).unwrap();

    let read_as_cog = |pane: &proto::Pane| {
        pane.harness.as_deref() == Some("cog") && pane.agent_state() == proto::AgentState::Working
    };
    let said = events_until(&mut events, "p1's agent to be cog, at work", |events| {
        changed_panes(events).any(read_as_cog)
    });
    for pane in changed_panes(&said) {
        assert_ne!(pane.agent_state(), proto::AgentState::Idle, "its agent is still at work");
        assert!(!pane.finished_unseen, "its agent is still at work");
    }
}

/// The records of the panes that `events` say changed.
fn changed_panes(events: &[proto::Event]) -> impl Iterator<Item = &proto::Pane> {
    events.iter().filter_map(|event| match &event.event {
        Some(proto::event::Event::PaneChanged(changed)) => changed.pane.as_ref(),
        _ => None,
    })
}
