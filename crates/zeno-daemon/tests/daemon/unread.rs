//! A pane's program that stops reading its input, as the daemon publishes it on the pane's
//! record (`Pane.unread_input`): real programs on a real terminal, each in one process group as
//! an agent is, so the evidence of reading the daemon keeps is about one program throughout.

use std::time::Duration;

use crate::support::*;
use proto::input_event::{self, Input as Event};
use zeno_harness::Input;

/// How long input waits unread before a program that was reading is called stopped.
const STUCK_AFTER: Duration = Duration::from_secs(5);

/// A pane running `script` under `sh -c`, once it has printed `ready`.
fn running(control: &mut Control, pane: &str, script: &str) {
    let create = proto::pane_request::Create {
        command: Some(format!("sh -c '{script}'")),
        grid: Some(proto::Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 }),
        ..create(pane, in_new_tab(&format!("t-{pane}")))
    };
    make(control, create);
    until_text(control, pane, "ready");
}

fn send(input: &mut Input, pane: &str, text: &str, enter: bool) {
    input.send(
        pane,
        Event::Send(input_event::Send { text: text.to_string(), enter, ..Default::default() }),
    );
}

fn unread(control: &mut Control, pane: &str) -> Option<proto::UnreadInput> {
    snapshot(control)
        .panes
        .into_iter()
        .find(|record| record.pane == pane)
        .unwrap_or_else(|| panic!("no pane {pane}"))
        .unread_input
}

/// Asserts the pane is not called stopped, however long what was sent to it waits.
#[track_caller]
fn never_stopped(daemon: &Daemon, control: &mut Control, pane: &str) {
    let mut logging = following(daemon);
    daemon.advance(STUCK_AFTER);
    let waited = daemon.advance(STUCK_AFTER);
    let stopped = [r#""event":"daemon.pane.unread_input""#];
    assert_eq!(logging.count_logged(waited, &stopped), 0, "{pane} was called stopped");
    assert_eq!(unread(control, pane), None);
}

/// Waits until the daemon has taken everything sent before this on `input`, which it takes in
/// order, by sending `fence` to p2, which shows what it is sent.
fn until_taken(control: &mut Control, input: &mut Input, fence: &str) {
    send(input, "p2", fence, true);
    until_text(control, "p2", fence);
}

/// Types into `pane` by a request, which a daemon whose clock moves waits for.
fn types(control: &mut Control, name: &str, text: &str, enter: bool) {
    let send = proto::pane_request::Send {
        pane: name.to_string(),
        text: text.to_string(),
        enter,
        ..Default::default()
    };
    expect(control, pane(proto::pane_request::Request::Send(send)), proto::Outcome::Done);
}

/// A program that has read its input and then leaves what is sent unread is published stopped,
/// with what waits and which program leads its group, and cleared once it reads again.
#[test]
fn a_program_that_stops_reading_is_published_until_it_reads_again() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    running(
        &mut control,
        "p1",
        "stty raw -echo; printf ready; head -c 1 >/dev/null; printf took; \
         while [ ! -f \"$HOME/go\" ]; do sleep 1; done; printf reading; cat >/dev/null",
    );
    types(&mut control, "p1", "x", false);
    until_text(&mut control, "p1", "took");
    until_seen_reading(&daemon, "p1");
    types(&mut control, "p1", "hello", false);

    daemon.advance(STUCK_AFTER.saturating_sub(Duration::from_secs(1)));
    assert_eq!(unread(&mut control, "p1"), None, "called stopped too soon");
    daemon.advance(Duration::from_secs(1));
    let stopped = unread(&mut control, "p1").expect("p1 is published stopped");
    assert_eq!(stopped.bytes, 5, "{stopped:?}");
    assert_eq!(stopped.program, "sh", "{stopped:?}");
    assert!(stopped.pid > 0 && stopped.since_ms > 0, "{stopped:?}");

    std::fs::write(daemon.root().join("home/go"), "").unwrap();
    until_text(&mut control, "p1", "reading");
    until_some("p1 to be published reading again", || {
        unread(&mut control, "p1").is_none().then_some(())
    });
}

/// An agent started through a wrapper script is named as detection knows it, not by the wrapper
/// that leads its process group.
///
/// The agent here runs no other program, as the fake agent does often. A process just forked to run
/// one looks like the agent itself, and a daemon looking then takes it for the agent until it looks
/// again, 5 s later by the machine's clock.
#[test]
fn an_agent_under_a_wrapper_that_stops_reading_is_named_as_the_agent() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let agent =
        r#"echo $$ > "$HOME/pid"; printf ready; read a; printf got; read b < "$HOME/never""#;
    std::fs::write(daemon.root().join("home/claude"), agent).unwrap();
    running(&mut control, "p1", r#"mkfifo "$HOME/never"; sh "$HOME/claude"; true"#);
    until_some("the agent to be found", || snapshot(&mut control).panes[0].harness.clone());
    types(&mut control, "p1", "x", true);
    until_text(&mut control, "p1", "got");
    until_seen_reading(&daemon, "p1");
    types(&mut control, "p1", "hello", true);

    daemon.advance(STUCK_AFTER);
    let stopped = unread(&mut control, "p1").expect("p1 is published stopped");
    assert_eq!(stopped.program, "claude", "{stopped:?}");
    let agent_pid = std::fs::read_to_string(daemon.root().join("home/pid")).unwrap();
    assert_eq!(stopped.pid.to_string(), agent_pid.trim(), "the agent's pid, not the wrapper's");
}

#[test]
fn a_wrapper_that_stops_reading_after_its_agent_exits_is_named_as_the_wrapper() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    std::fs::write(
        daemon.root().join("home/claude"),
        "printf ready; read a; printf got; read b; printf exiting",
    )
    .unwrap();
    running(
        &mut control,
        "p1",
        r#"echo $$ > "$HOME/wrapper.pid"; mkfifo "$HOME/never"; sh "$HOME/claude"; printf wrapped; read held < "$HOME/never""#,
    );
    until_some("the agent to be found", || snapshot(&mut control).panes[0].harness.clone());
    types(&mut control, "p1", "x", true);
    until_text(&mut control, "p1", "got");
    until_seen_reading(&daemon, "p1");
    types(&mut control, "p1", "exit", true);
    until_text(&mut control, "p1", "wrapped");
    types(&mut control, "p1", "hello", true);

    daemon.advance(STUCK_AFTER);
    let stopped = unread(&mut control, "p1").expect("p1 is published stopped");
    let wrapper_pid = std::fs::read_to_string(daemon.root().join("home/wrapper.pid")).unwrap();
    assert_eq!(stopped.program, "sh", "{stopped:?}");
    assert_eq!(stopped.pid.to_string(), wrapper_pid.trim(), "{stopped:?}");
}

/// A process an agent has forked, and that runs no program of its own yet, looks exactly like the
/// agent. Here it stays that way for as long as the test runs.
#[test]
fn an_agent_under_a_wrapper_is_not_taken_for_a_process_it_forked() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let agent = r#"echo $$ > "$HOME/pid"; (read held < "$HOME/never") & printf ready; read a; printf got; read b < "$HOME/never""#;
    std::fs::write(daemon.root().join("home/claude"), agent).unwrap();
    running(&mut control, "p1", r#"mkfifo "$HOME/never"; sh "$HOME/claude"; true"#);
    until_some("the agent to be found", || snapshot(&mut control).panes[0].harness.clone());
    types(&mut control, "p1", "x", true);
    until_text(&mut control, "p1", "got");
    until_seen_reading(&daemon, "p1");
    types(&mut control, "p1", "hello", true);

    daemon.advance(STUCK_AFTER);
    let stopped = unread(&mut control, "p1").expect("p1 is published stopped");
    let agent_pid = std::fs::read_to_string(daemon.root().join("home/pid")).unwrap();
    assert_eq!(stopped.pid.to_string(), agent_pid.trim(), "the agent's pid, not its child's");
}

/// A program that has not read anything yet - an agent still starting, with input sent as it
/// was launched - is never called stopped, however long that input waits.
#[test]
fn a_program_not_yet_reading_is_never_stopped() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    running(&mut control, "p1", "stty raw -echo; printf ready; sleep 600");
    types(&mut control, "p1", "hello", false);
    never_stopped(&daemon, &mut control, "p1");
}

/// Read line by line, half a line counts as nothing waiting: a program that read a line and
/// waits for the next while half of it is typed is reading, not stopped.
#[test]
fn half_a_line_typed_is_not_input_left_unread() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    running(&mut control, "p1", "printf ready; read a; printf got; read b; sleep 600");
    types(&mut control, "p1", "one", true);
    until_text(&mut control, "p1", "got");
    until_seen_reading(&daemon, "p1");
    types(&mut control, "p1", "two, half typed", false);
    never_stopped(&daemon, &mut control, "p1");
}

#[test]
fn unread_pointer_reports_do_not_count_as_stuck_input() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    running(&mut control, "p2", "printf ready; cat");
    running(
        &mut control,
        "p1",
        "stty raw -echo; printf \"\\033[?1000h\\033[?1006hready\"; \
         head -c 1 >/dev/null; printf took; \
         while [ ! -f \"$HOME/drain\" ]; do sleep 1; done; cat >\"$HOME/heard\"",
    );
    send(&mut input, "p1", "x", false);
    until_text(&mut control, "p1", "took");
    until_seen_reading(&daemon, "p1");

    let wheel =
        || Event::Wheel(input_event::Wheel { dy: 1.0, x: 15.0, y: 25.0, ..Default::default() });
    input.send("p1", wheel());
    until_taken(&mut control, &mut input, "first fence");
    never_stopped(&daemon, &mut control, "p1");

    let typed = "hello";
    send(&mut input, "p1", typed, false);
    input.send("p1", wheel());
    until_taken(&mut control, &mut input, "second fence");
    daemon.advance(STUCK_AFTER);
    let stopped = unread(&mut control, "p1").expect("unread keys make p1 stuck");
    assert_eq!(stopped.bytes as usize, typed.len(), "{stopped:?}");

    std::fs::write(daemon.root().join("home/drain"), "").unwrap();
    let heard = daemon.root().join("home/heard");
    until_some("p1 to read wheel reports on both sides of the keys", || {
        let read = std::fs::read_to_string(&heard).ok()?;
        let (before, after) = read.split_once(typed)?;
        (before.contains("\x1b[<") && after.contains("\x1b[<")).then_some(())
    });
    until_some("p1 to be published reading again", || {
        unread(&mut control, "p1").is_none().then_some(())
    });
}

/// Pointer input for a program that has stopped reading never reaches it: neither what was
/// queued behind input it had not taken when it was called stopped, nor what arrived after.
/// What it reads once it reads again is what was typed, with no stale wheel turn in it.
#[test]
fn a_program_that_stops_reading_is_sent_none_of_the_pointer_input_meanwhile() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let mut input = Input::connect(daemon.socket_path());
    running(&mut control, "p2", "printf ready; cat");
    // The alternate screen with alternate scroll turns a wheel turn into arrows, so the turn
    // needs no mouse report to be seen.
    running(
        &mut control,
        "p1",
        "stty raw -echo; printf \"\\033[?1049h\\033[?1007h\"; printf ready; \
         head -c 1 >/dev/null; printf took; \
         while [ ! -f \"$HOME/go\" ]; do sleep 1; done; cat >\"$HOME/heard\"",
    );
    send(&mut input, "p1", "x", false);
    until_text(&mut control, "p1", "took");
    until_seen_reading(&daemon, "p1");
    // More than any terminal holds, so the wheel turn behind it waits in the daemon's queue.
    let typed = "y".repeat(256 * 1024);
    input.send("p1", Event::Paste(input_event::Paste { text: typed.clone(), confirmed: true }));
    let wheel =
        || Event::Wheel(input_event::Wheel { dy: 1.0, x: 15.0, y: 25.0, ..Default::default() });
    input.send("p1", wheel());
    until_taken(&mut control, &mut input, "third fence");
    daemon.advance(STUCK_AFTER);
    assert!(unread(&mut control, "p1").is_some(), "p1 is not published stopped");
    input.send("p1", wheel());
    send(&mut input, "p1", "end", false);
    // While the program in p1 is still stopped.
    until_taken(&mut control, &mut input, "fourth fence");
    std::fs::write(daemon.root().join("home/go"), "").unwrap();

    let heard = daemon.root().join("home/heard");
    let read = until_some("p1 to read what was typed", || {
        std::fs::read(&heard).ok().filter(|read| read.ends_with(b"end"))
    });
    assert!(!read.contains(&0x1b), "a wheel turn reached the program");
    assert_eq!(read.len(), typed.len() + b"end".len(), "only what was typed was read");
}

fn send_request(name: &str, text: &str) -> proto::request::Service {
    pane(proto::pane_request::Request::Send(proto::pane_request::Send {
        pane: name.to_string(),
        text: text.to_string(),
        ..Default::default()
    }))
}

/// A control connection's send is answered: DONE once queued, NOT_THERE for a pane the daemon
/// does not hold, and REFUSED, naming why, once the program has stopped reading and its queue is
/// full - where an input connection's send of the same is dropped without a word.
#[test]
fn a_send_the_daemon_could_not_queue_is_refused_saying_why() {
    let daemon = daemon();
    let mut control = daemon.connect();
    running(
        &mut control,
        "p1",
        "stty raw -echo; printf ready; head -c 5 >/dev/null; printf took; sleep 120",
    );
    expect(&mut control, send_request("p1", "hello"), proto::Outcome::Done);
    until_text(&mut control, "p1", "took");
    expect(&mut control, send_request("p9", "hello"), proto::Outcome::NotThere);

    let line = "x".repeat(256);
    let refused = (0..4096)
        .map(|_| control.ask(send_request("p1", &line)).answer)
        .find(|answer| answer.outcome() != proto::Outcome::Done)
        .expect("a send to a pane whose program never reads is refused once its queue is full");
    assert_eq!(refused.outcome(), proto::Outcome::Refused, "{refused:?}");
    assert!(refused.reason.contains("stopped reading its input"), "{}", refused.reason);
}
