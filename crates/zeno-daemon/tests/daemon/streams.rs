//! Stream connections: a bridge attached to a pane gets a replay, then the pane's output, under
//! credit (MIP-3 section 4, Fencil: daemon-stream-flow-control).

use crate::support::*;

fn running(name: &str, tab: &str, command: &str) -> proto::pane_request::Create {
    proto::pane_request::Create {
        command: Some(command.to_string()),
        grid: Some(proto::Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 }),
        ..create(name, in_new_tab(tab))
    }
}

/// A shell loop that waits for `flag` to exist, then runs `then`: how a test tells a pane's
/// program to go on without typing into it.
fn after(flag: &std::path::Path, then: &str) -> String {
    format!("while [ ! -e {} ]; do sleep 0.02; done; {then}", flag.display())
}

fn raise(flag: &std::path::Path) {
    std::fs::write(flag, "").expect("a flag file");
}

/// Waits for a stream just attached to bring its pane's screen, so that what the pane prints from
/// now on comes as output rather than as part of that replay.
fn until_replayed(stream: &mut Stream) {
    let mut surface = Surface::new(80, 24);
    surface.follow(stream, "the first replay", false, |surface| surface.replays > 0);
}

#[test]
fn a_bridge_is_brought_to_the_pane_by_a_replay_and_then_follows_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let flag = daemon.root().join("go");
    make(
        &mut control,
        running("p1", "t1", &format!("echo before; {}", after(&flag, "echo after"))),
    );
    let shown = until_text(&mut control, "p1", "before");

    let mut stream = attached(&daemon, "p1", false);
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "the replay", true, |surface| surface.replays > 0);
    assert!(surface.attached.is_some(), "the offset comes before the replay");
    assert_eq!(surface.text().trim_end(), shown.trim_end(), "the replay is the pane's screen");
    assert_eq!(surface.output, 0);

    raise(&flag);
    surface.follow(&mut stream, "output after the replay", true, |surface| {
        surface.screen().contains("after")
    });
    assert!(surface.output > 0, "it came as output, not another replay");

    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    surface.follow(&mut stream, "the pane closing", true, |surface| surface.detached.is_some());
    assert_eq!(surface.detached, Some(proto::DetachReason::Closed));
    surface.follow(&mut stream, "the daemon hanging up", true, |surface| surface.ended);
}

#[test]
fn nothing_is_lost_or_doubled_between_the_replay_and_the_output_after_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(
        &mut control,
        running("p1", "t1", "i=0; while [ $i -lt 20000 ]; do echo n$i; i=$((i+1)); done; echo end"),
    );
    // Attached while the loop runs, so the replay holds some rows and output the rest.
    let mut stream = attached(&daemon, "p1", false);
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "the loop's end", true, |surface| {
        surface.screen().lines().any(|line| line == "end")
    });

    let numbers: Vec<u32> = surface
        .text()
        .lines()
        .filter_map(|line| line.strip_prefix('n').and_then(|number| number.parse().ok()))
        .collect();
    let expected: Vec<u32> = (0..20000).collect();
    assert!(surface.output > 0, "attached after the loop had finished, which proves nothing");
    assert!(numbers == expected, "every row once, in order; {} rows arrived", numbers.len());
}

#[test]
fn a_second_bridge_is_refused_unless_it_takes_over_and_the_first_is_told() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, create("p1", in_new_tab("t1")));

    let mut first = attached(&daemon, "p1", false);
    let mut first_surface = Surface::new(80, 24);
    first_surface.follow(&mut first, "the first attach", true, |surface| surface.replays > 0);

    let mut second = attached(&daemon, "p1", false);
    let mut refused = Surface::new(80, 24);
    refused.follow(&mut second, "a refusal", true, |surface| surface.refused.is_some());
    let said = refused.refused.unwrap();
    assert_eq!(said.kind(), proto::AttachRefusal::AttachedElsewhere);
    assert!(said.reason.contains("takeover"), "{}", said.reason);

    let mut third = attached(&daemon, "p1", true);
    let mut taking = Surface::new(80, 24);
    taking.follow(&mut third, "the takeover's replay", true, |surface| surface.replays > 0);
    first_surface.follow(&mut first, "the displaced bridge told", true, |surface| {
        surface.detached.is_some()
    });
    assert_eq!(first_surface.detached, Some(proto::DetachReason::TakenOver));

    let mut missing = attached(&daemon, "nowhere", false);
    let mut nothing = Surface::new(80, 24);
    nothing.follow(&mut missing, "a refusal", true, |surface| surface.refused.is_some());
    let said = nothing.refused.unwrap();
    assert_eq!(said.kind(), proto::AttachRefusal::NoPane);
    assert!(said.reason.contains("no pane nowhere"), "{}", said.reason);
}

#[test]
fn a_pane_whose_process_ends_detaches_its_bridge_saying_so() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let flag = daemon.root().join("go");
    make(&mut control, running("p1", "t1", &after(&flag, "exit 3")));
    let mut stream = attached(&daemon, "p1", false);
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "the replay", true, |surface| surface.replays > 0);
    raise(&flag);
    surface.follow(&mut stream, "the pane exiting", true, |surface| surface.detached.is_some());
    assert_eq!(surface.detached, Some(proto::DetachReason::Exited));
}

/// A bridge attaching after the fact is shown every kind of character as it was printed: wide,
/// combining, box drawing, and an emoji joined from three. The lines are the ones herdr's replay
/// was recorded carrying (corpus/herdr-0.8.0/frame-fidelity).
#[test]
fn a_replay_shows_each_character_as_it_was_printed() {
    let facts = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../corpus/herdr-0.8.0/frame-fidelity/FACTS.json"
    ))
    .expect("the recorded facts");
    let facts: serde_json::Value = serde_json::from_str(&facts).expect("JSON");
    let lines: Vec<&str> = facts["payload_lines"]
        .as_array()
        .expect("payload_lines")
        .iter()
        .map(|line| line.as_str().expect("a line"))
        .collect();
    let quoted: Vec<String> = lines.iter().map(|line| format!("'{line}'")).collect();

    let daemon = daemon();
    let mut control = daemon.connect();
    let command = format!("printf '%s\\n' {}; echo printed", quoted.join(" "));
    make(&mut control, running("p1", "t1", &command));
    until_text(&mut control, "p1", "printed\n");

    let mut stream = attached(&daemon, "p1", false);
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "the replay", true, |surface| surface.replays > 0);
    let shown = surface.text();
    for line in lines {
        assert!(shown.lines().any(|row| row == line), "{line:?} is not in the replay: {shown:?}");
    }
}

#[test]
fn a_bridge_sizes_its_pane_and_the_size_stays_when_it_goes() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let out = daemon.root().join("size");
    make(
        &mut control,
        running(
            "p1",
            "t1",
            &format!(
                "while :; do stty size > {0}.new; mv {0}.new {0}; sleep 0.05; done",
                out.display()
            ),
        ),
    );
    let mut stream = attached(&daemon, "p1", false);
    stream.resize(proto::Grid { cols: 100, rows: 30, width_px: 1000, height_px: 600 });
    until_some("the program to see its new size", || {
        std::fs::read_to_string(&out).ok().filter(|size| size.trim() == "30 100")
    });

    // And keeps it once the bridge has gone: nothing but another bridge sizes a pane (MIP-3
    // section 4), so a program running on in a window that closed is not reflowed.
    drop(stream);
    for _ in 0..3 {
        let _ = std::fs::remove_file(&out);
        let size = until_some("the program to look at its size again", || {
            std::fs::read_to_string(&out).ok().filter(|size| !size.is_empty())
        });
        assert_eq!(size.trim(), "30 100", "the size after the bridge went");
    }
}

/// What a layout reads for a pane's size: the size it was made at, then whatever the last bridge
/// asked for. A read, so it produces no event a window would have to act on.
#[test]
fn every_panes_size_is_read_back_and_follows_the_bridge_that_sized_it() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, running("p1", "t1", "sleep 30"));
    make(&mut control, create("p2", in_new_tab("t2")));
    let sizes = |control: &mut Control| -> Vec<(String, u32, u32)> {
        let asked = expect(control, read_grids_request(), proto::Outcome::Done);
        assert!(asked.events.is_empty(), "reading sizes changed something: {:?}", asked.events);
        let Some(proto::answer::Detail::Grids(grids)) = asked.answer.detail else {
            panic!("a read of the sizes was answered with none: {:?}", asked.answer);
        };
        let mut sizes: Vec<(String, u32, u32)> =
            grids.panes.into_iter().map(|(pane, grid)| (pane, grid.cols, grid.rows)).collect();
        sizes.sort();
        sizes
    };
    assert_eq!(
        sizes(&mut control),
        [("p1".to_string(), 80, 24), ("p2".to_string(), 80, 24)],
        "p1 is the size it was made at, and p2 was made at none, so a terminal's traditional size"
    );

    let mut stream = attached(&daemon, "p1", false);
    stream.resize(proto::Grid { cols: 100, rows: 30, width_px: 1000, height_px: 600 });
    until_some("the read to say the size the bridge asked for", || {
        sizes(&mut control).contains(&("p1".to_string(), 100, 30)).then_some(())
    });
}

fn size_of(control: &mut Control, pane: &str) -> Option<(u32, u32)> {
    let asked = expect(control, read_grids_request(), proto::Outcome::Done);
    let Some(proto::answer::Detail::Grids(grids)) = asked.answer.detail else {
        panic!("a read of the sizes was answered with none: {:?}", asked.answer);
    };
    grids.panes.get(pane).map(|grid| (grid.cols, grid.rows))
}

/// A helper is made in a tab no window may ever show, so no bridge sizes it. Left at 80x24, its
/// agent redraws in full far more often than its parent does.
#[test]
fn a_pane_made_beside_nothing_takes_a_size_a_window_gave() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, running("p1", "t1", "sleep 30"));
    make(&mut control, running("p2", "t2", "sleep 30"));
    let resized = |control: &mut Control, pane: &str, cols, rows| {
        let mut stream = attached(&daemon, pane, false);
        stream.resize(proto::Grid { cols, rows, width_px: 0, height_px: 0 });
        until_some("the pane to take the size its bridge asked for", || {
            (size_of(control, pane) == Some((cols, rows))).then_some(())
        });
    };
    resized(&mut control, "p1", 132, 43);
    resized(&mut control, "p2", 100, 30);

    make(&mut control, helper("h1", "p1", among_helpers("t3", "p1's helpers")));
    assert_eq!(size_of(&mut control, "h1"), Some((132, 43)), "its parent's size");
    make(&mut control, create("p3", in_new_tab("t4")));
    assert_eq!(size_of(&mut control, "p3"), Some((100, 30)), "the size given most recently");

    resized(&mut control, "p1", 54, 70);
    expect(&mut control, close_request("h1"), proto::Outcome::Done);
    make(&mut control, helper("h2", "p1", among_helpers("t7", "p1's helpers")));
    assert_eq!(size_of(&mut control, "h2"), Some((80, 70)), "a narrow parent");
    make(&mut control, create("p4", in_new_tab("t5")));
    assert_eq!(size_of(&mut control, "p4"), Some((80, 70)), "a narrow last resize");
    make(&mut control, create("p5", beside("p1", proto::Side::Right)));
    assert_eq!(size_of(&mut control, "p5"), Some((54, 70)), "a real neighbor");

    let mut explicit = create("p6", in_new_tab("t6"));
    explicit.grid = Some(proto::Grid { cols: 40, rows: 10, width_px: 0, height_px: 0 });
    make(&mut control, explicit);
    assert_eq!(size_of(&mut control, "p6"), Some((40, 10)), "an explicit grid");
}

/// The daemon keeps what a pane no window shows has printed, as it does for any other.
#[test]
fn a_helper_nobody_shows_keeps_what_scrolled_off_its_screen() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(&mut control, running("p1", "t1", "sleep 30"));
    let printing = proto::pane_request::Create {
        command: Some("seq -f 'line %g' 1 500; echo printed; sleep 30".to_string()),
        ..helper("h1", "p1", among_helpers("t2", "p1's helpers"))
    };
    make(&mut control, printing);
    until_text(&mut control, "h1", "printed");

    let text = read_text(&mut control, "h1", 0, 600);
    assert!(text.total_rows >= 500, "{} rows are kept of the 500 printed", text.total_rows);
    for line in ["line 1\n", "line 250\n", "line 500\n"] {
        assert!(text.text.contains(line), "{line:?} is not in what was read");
    }
}

#[test]
fn a_bridge_that_stops_acknowledging_falls_behind_and_is_caught_up_with_the_screen() {
    let daemon = daemon();
    let mut control = daemon.connect();
    make(
        &mut control,
        running(
            "p1",
            "t1",
            "yes | head -c 3000000; echo; echo flooded; while :; do sleep 1; echo tick; done",
        ),
    );
    let mut stream = attached(&daemon, "p1", false);
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "falling behind", false, |surface| surface.behind > 0);
    assert!(
        surface.output <= 256 * 1024 + 64 * 1024,
        "at most the window and one read before falling behind, and {} arrived",
        surface.output
    );

    until_text(&mut control, "p1", "flooded");
    let replays = surface.replays;
    surface.follow(&mut stream, "a catch-up", true, |surface| surface.replays > replays);
    assert_eq!(surface.behind, 1, "told once");
    let caught_up = surface.text();
    assert!(caught_up.contains("flooded"), "the catch-up shows the screen: {caught_up:?}");
    assert!(
        caught_up.len() < 1_000_000,
        "the catch-up carries the screen, not the history the surface missed"
    );

    let output = surface.output;
    surface.follow(&mut stream, "output again", true, |surface| surface.output > output);
}

#[test]
fn a_closed_pane_lets_go_of_its_terminal_even_when_its_bridge_has_stopped_reading() {
    use std::fs::OpenOptions;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    // A stalled writer timing out would also release the pane if detach were broken.
    let daemon = daemon_with(&[("ZENO_DAEMON_STALLED_WRITE_MS", "180000")]);
    let mut control = daemon.connect();
    let mut logging = following(&daemon);
    let tty_path = daemon.root().join("tty");
    let go = daemon.root().join("go");
    let flood = format!(
        "trap '' HUP; tty > {}; {}",
        tty_path.display(),
        after(&go, "while printf '%4096s' x; do :; done")
    );
    make(&mut control, running("p1", "t1", &flood));
    until_file(&tty_path, "the pane's terminal path");
    let name = std::fs::read_to_string(&tty_path).unwrap();
    let path = std::path::Path::new(name.trim());
    // An independent slave descriptor sees the master close even if the pane's program dies.
    let slave = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(path)
        .unwrap();
    let hung_up = || {
        let mut poll = libc::pollfd { fd: slave.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: poll describes one live descriptor and the call does not keep the pointer.
        let result = unsafe { libc::poll(&raw mut poll, 1, 0) };
        // macOS revokes descriptors to a controlling terminal when its session leader
        // exits. The device still exists if the master is held.
        (result > 0 && poll.revents & libc::POLLHUP != 0) || matches!(path.try_exists(), Ok(false))
    };
    assert!(!hung_up(), "the terminal is still open before close");

    let mut stream = Stream::connect(daemon.socket_path());
    stream.attach_with_window("p1", None, false, Some(4 << 20));
    until_replayed(&mut stream);
    raise(&go);
    let logged = logging.logged_until("daemon.stream.behind", zeno_harness::PATIENCE);
    assert!(
        logged.iter().any(|line| line.line.contains("daemon.stream.behind")),
        "the unread bridge never filled its credit window"
    );

    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    until("the terminal's slave to see the master close", hung_up, || {
        "the daemon still holds the pane's master".to_string()
    });
}

/// A bridge that stops acknowledging holds its program for a grace period and no longer: then it
/// is behind, and the program goes on.
#[test]
fn a_bridge_that_stops_acknowledging_is_behind_after_a_grace_and_the_program_goes_on() {
    let daemon = daemon();
    let mut control = daemon.connect();
    let mut logging = following(&daemon);
    let flag = daemon.root().join("go");
    make(
        &mut control,
        running("p1", "t1", &after(&flag, "yes | head -c 3000000; echo; echo flooded")),
    );
    let mut stream = attached(&daemon, "p1", false);
    until_replayed(&mut stream);
    raise(&flag);
    let mut owed = 0;
    loop {
        match stream.next_within(zeno_harness::PATIENCE) {
            Some(Some(proto::stream_message::Message::Output(bytes))) => {
                owed += bytes.len() as u64;
            }
            Some(Some(proto::stream_message::Message::Behind(_))) => break,
            Some(Some(_)) => {}
            Some(None) | None => panic!("never behind"),
        }
    }
    // Timed by the daemon, from the output that filled the window to the notice: a reader here
    // stamps each frame only when it is scheduled to read it, which shortens the silence it sees.
    let lines = logging.logged_until("daemon.stream.behind", zeno_harness::PATIENCE);
    let line = lines.iter().find(|line| line.line.contains("daemon.stream.behind")).unwrap();
    let behind: serde_json::Value = serde_json::from_str(&line.line).expect("a JSON log line");
    let held: u64 = behind["held_ms"].as_str().and_then(|held| held.parse().ok()).expect("held_ms");
    assert!(
        held >= 100,
        "behind {held} ms after the window filled: the program should have waited out the \
         100 ms grace for credit first"
    );
    stream.credit(owed);
    until_text(&mut control, "p1", "flooded");
    let mut surface = Surface::new(80, 24);
    surface.follow(&mut stream, "the catch-up", true, |surface| surface.replays > 0);
    assert_eq!(surface.behind, 0, "told once");
}

/// A bridge that fell behind is caught up only once half its window is free, not at the window's
/// edge, so a slow bridge crediting in batches is not flipped between the two: each flip is a
/// catch-up composed under the pane's lock.
#[test]
fn a_slow_bridge_crediting_in_batches_is_not_thrashed() {
    const WINDOW: u64 = 256 * 1024;
    const BATCH: u64 = WINDOW / 8;
    let daemon = daemon();
    let mut control = daemon.connect();
    let flag = daemon.root().join("go");
    make(
        &mut control,
        running("p1", "t1", &after(&flag, "yes | head -c 3000000; echo; echo flooded")),
    );
    let mut stream = attached(&daemon, "p1", false);
    until_replayed(&mut stream);
    raise(&flag);

    let (mut received, mut credited, mut owed) = (0, 0, 0);
    // Once a window has arrived the bridge stops crediting until it is told it is behind, which
    // a stall past the grace brings; then it credits a batch at a time.
    let (mut holding, mut behind, mut tail) = (false, false, Vec::new());
    // What was unacknowledged when each catch-up came.
    let mut caught_up = Vec::new();
    let deadline = std::time::Instant::now() + zeno_harness::PATIENCE;
    while !String::from_utf8_lossy(&tail).contains("flooded") {
        assert!(std::time::Instant::now() < deadline, "the flood never ended");
        match stream.next_within(std::time::Duration::from_millis(100)) {
            Some(Some(proto::stream_message::Message::Output(bytes))) => {
                received += bytes.len() as u64;
                owed += bytes.len() as u64;
                tail.extend_from_slice(&bytes);
            }
            Some(Some(proto::stream_message::Message::Behind(_))) => {
                (holding, behind) = (false, true);
            }
            Some(Some(proto::stream_message::Message::Replay(bytes))) if behind => {
                behind = false;
                caught_up.push(received - credited);
                tail.extend_from_slice(&bytes);
            }
            Some(None) => panic!("the daemon hung up"),
            _ => {}
        }
        tail.drain(..tail.len().saturating_sub(4096));
        if caught_up.is_empty() && !behind && received >= WINDOW {
            holding = true;
        }
        if holding {
            continue;
        }
        // Behind, every byte sent before the notice has arrived and nothing more comes until the
        // catch-up, so one batch at a time shows which credit brings it.
        let batches = if behind { 1 } else { owed / BATCH };
        for _ in 0..batches.min(owed / BATCH) {
            std::thread::sleep(std::time::Duration::from_millis(20));
            stream.credit(BATCH);
            credited += BATCH;
            owed -= BATCH;
        }
    }
    assert!(!caught_up.is_empty(), "the stall never put the bridge behind");
    assert!(
        caught_up.iter().all(|&unacknowledged| unacknowledged <= WINDOW / 2),
        "caught up with {caught_up:?} bytes unacknowledged; not before half the window is free"
    );
}

/// A bridge across a slow link asks for a larger window, and gets it within the daemon's bounds.
#[test]
fn a_bridge_is_sent_the_window_it_asked_for_before_it_falls_behind() {
    const KIB: u64 = 1024;
    for (asked, window) in [(None, 256 * KIB), (Some(1024 * KIB), 1024 * KIB), (Some(1), 64 * KIB)]
    {
        let daemon = daemon();
        let mut control = daemon.connect();
        let flag = daemon.root().join("go");
        make(&mut control, running("p1", "t1", &after(&flag, "yes | head -c 3000000")));
        let mut stream = Stream::connect(daemon.socket_path());
        stream.attach_with_window("p1", None, false, asked);
        until_replayed(&mut stream);
        raise(&flag);
        let mut sent = 0;
        loop {
            match stream.next_within(zeno_harness::PATIENCE) {
                Some(Some(proto::stream_message::Message::Output(bytes))) => {
                    sent += bytes.len() as u64;
                }
                Some(Some(proto::stream_message::Message::Behind(_))) => break,
                Some(Some(_)) => {}
                Some(None) | None => panic!("never behind"),
            }
        }
        // Output goes while there is room, so the last read may overshoot the window.
        assert!(
            (window..window + 64 * KIB).contains(&sent),
            "asked for {asked:?}: sent {sent} bytes before falling behind, not a {window}-byte window"
        );
    }
}
