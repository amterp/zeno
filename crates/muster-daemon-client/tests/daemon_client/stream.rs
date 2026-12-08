//! The stream client a bridge draws a pane with, against the real daemon: it writes what the
//! daemon sends, acknowledges output, and ends when the pane is no longer its own.

use std::io::Write;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use muster_daemon_client::stream::{AttachError, Attachment, Ended, Happened};
use muster_daemon_proto as proto;
use muster_harness::requests::*;
use muster_harness::{Daemon, until, until_some};

const GRID: proto::Grid = proto::Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 };

fn running(name: &str, tab: &str, command: &str) -> proto::pane_request::Create {
    proto::pane_request::Create {
        command: Some(command.to_string()),
        grid: Some(GRID),
        ..create(name, in_new_tab(tab))
    }
}

/// What a surface was sent, and how much it may hold before it stops reading.
#[derive(Clone)]
struct Surface {
    written: Arc<Mutex<Vec<u8>>>,
    stops_at_bytes: Arc<(Mutex<usize>, Condvar)>,
}

impl Default for Surface {
    fn default() -> Surface {
        Surface::stopping_at(usize::MAX)
    }
}

impl Surface {
    fn stopping_at(bytes: usize) -> Surface {
        let stops_at_bytes = Arc::new((Mutex::new(bytes), Condvar::new()));
        Surface { written: Arc::default(), stops_at_bytes }
    }

    fn stop_at(&self, bytes: usize) {
        *self.stops_at_bytes.0.lock().unwrap() = bytes;
        self.stops_at_bytes.1.notify_all();
    }

    fn holds_bytes(&self) -> usize {
        self.written.lock().unwrap().len()
    }

    fn screen(&self) -> String {
        // Copied out first, so the surface is never kept waiting on a parse.
        let written = self.written.lock().unwrap().clone();
        let mut terminal = muster_vt::Terminal::new(80, 24).unwrap();
        terminal.write(&written);
        terminal.viewport(80, 24).render()
    }

    fn shows(&self, text: &str) -> bool {
        self.screen().contains(text)
    }

    /// Whether `text` is among the last bytes written, without parsing all of them.
    fn ends_with(&self, text: &str) -> bool {
        let written = self.written.lock().unwrap();
        let tail = &written[written.len().saturating_sub(4096)..];
        String::from_utf8_lossy(tail).contains(text)
    }
}

impl Write for Surface {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let (stops_at, raised) = &*self.stops_at_bytes;
        let holds = self.holds_bytes();
        drop(raised.wait_while(stops_at.lock().unwrap(), |stops_at| holds >= *stops_at).unwrap());
        self.written.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Pumping {
    ended: JoinHandle<Ended>,
    /// What happened, and how many bytes the surface held when it was said.
    happened: Receiver<(Happened, usize)>,
}

fn pump(attachment: Attachment, surface: &Surface) -> Pumping {
    let (tell, happened) = channel();
    let mut writer = surface.clone();
    let written = Arc::clone(&surface.written);
    let ended = std::thread::spawn(move || {
        attachment.pump(&mut writer, move |happening| {
            let _ = tell.send((happening, written.lock().unwrap().len()));
        })
    });
    Pumping { ended, happened }
}

fn open(daemon: &Daemon, pane: &str, takeover: bool) -> Attachment {
    Attachment::open(daemon.socket_path(), pane, GRID, takeover, "test").unwrap().0
}

#[test]
fn a_replay_then_the_panes_output_reach_the_surface_until_the_pane_closes() {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    let flag = daemon.root().join("go");
    let wait = format!("while [ ! -e {} ]; do sleep 0.02; done", flag.display());
    make(&mut control, running("p1", "t1", &format!("echo before; {wait}; echo after")));
    until_text(&mut control, "p1", "before");

    let surface = Surface::default();
    let pumping = pump(open(&daemon, "p1", false), &surface);
    until("the replay to show the screen", || surface.shows("before"), || surface.screen());
    std::fs::write(&flag, "").unwrap();
    until("output after the replay", || surface.shows("after"), || surface.screen());

    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    assert_eq!(pumping.ended.join().unwrap(), Ended::Detached(proto::DetachReason::Closed));
}

/// A burst far larger than the window reaches a surface that keeps up whole, because the pane's
/// program waits for the surface's credit rather than the surface missing output. The daemon's
/// clock is held, so its grace for a surface (100 ms) lasts however long this one takes.
#[test]
fn a_burst_reaches_a_surface_that_keeps_up_whole() {
    let daemon = Daemon::start_held();
    let mut control = daemon.connect();
    let flag = daemon.root().join("go");
    let burst = format!(
        "while [ ! -e {} ]; do sleep 0.02; done; yes | head -c 3000000; echo; echo flooded",
        flag.display()
    );
    make(&mut control, running("p1", "t1", &burst));

    let stops_at = 1_000_000;
    let surface = Surface::stopping_at(stops_at);
    let pumping = pump(open(&daemon, "p1", false), &surface);
    until("the replay", || surface.holds_bytes() > 0, || surface.screen());
    let replayed = surface.holds_bytes();
    std::fs::write(&flag, "").unwrap();
    until("the surface to stop", || surface.holds_bytes() >= stops_at, || surface.screen());
    // Long enough for the daemon to fill the surface's window.
    daemon.settle();
    surface.stop_at(usize::MAX);
    until("the burst to end on the surface", || surface.ends_with("flooded"), || surface.screen());
    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    pumping.ended.join().unwrap();

    let happened: Vec<_> = pumping.happened.try_iter().map(|(what, _)| what).collect();
    assert_eq!(happened, [], "a surface that keeps up is never behind");
    let written = surface.written.lock().unwrap();
    // "y\n" reaches the terminal as "y\r\n".
    let ys = String::from_utf8_lossy(&written[replayed..]).matches('y').count();
    assert_eq!(ys, 1_500_000, "every line of the burst reached the surface");
}

#[test]
fn a_surface_that_stalls_falls_behind_once_and_is_caught_up_with_the_screen() {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(
        &mut control,
        running(
            "p1",
            "t1",
            "yes | head -c 3000000; echo; echo flooded; while :; do sleep 0.2; echo tick; done",
        ),
    );
    let surface = Surface::stopping_at(0);
    let pumping = pump(open(&daemon, "p1", false), &surface);
    until_text(&mut control, "p1", "flooded");
    surface.stop_at(usize::MAX);

    let (behind, when_behind) = pumping.happened.recv().unwrap();
    assert_eq!(behind, Happened::Behind);
    let (Happened::CaughtUp(bytes), when_caught_up) = pumping.happened.recv().unwrap() else {
        panic!("falling behind is followed by a catch-up");
    };
    assert!(bytes < 1_000_000, "the catch-up carries the screen, not the history: {bytes}");
    assert_eq!(
        when_caught_up - when_behind,
        bytes,
        "a catch-up is reported once all of it is on the surface, and counts all of it"
    );
    until("the catch-up to show the screen", || surface.shows("flooded"), || surface.screen());
    let written = surface.holds_bytes();
    until("output to resume", || surface.holds_bytes() > written, || surface.screen());

    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    pumping.ended.join().unwrap();
    assert_eq!(pumping.happened.try_iter().count(), 0, "told once");
}

#[test]
fn a_resize_reaches_the_panes_terminal() {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    let out = daemon.root().join("size");
    let watch =
        format!("while :; do stty size > {0}.new; mv {0}.new {0}; sleep 0.05; done", out.display());
    make(&mut control, running("p1", "t1", &watch));

    let attachment = open(&daemon, "p1", false);
    let resizer = attachment.resizer();
    let pumping = pump(attachment, &Surface::default());
    resizer.resize(proto::Grid { cols: 100, rows: 30, width_px: 1000, height_px: 600 }).unwrap();
    until_some("the pane to see its new size", || {
        std::fs::read_to_string(&out).ok().filter(|size| size.trim() == "30 100")
    });

    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    pumping.ended.join().unwrap();
}

#[test]
fn a_takeover_ends_the_stream_it_displaced() {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, running("p1", "t1", "cat"));

    let first = pump(open(&daemon, "p1", false), &Surface::default());
    assert!(
        matches!(
            Attachment::open(daemon.socket_path(), "p1", GRID, false, "test"),
            Err(AttachError::Refused { kind: proto::AttachRefusal::AttachedElsewhere, .. })
        ),
        "a second attach without takeover is refused"
    );
    let second = pump(open(&daemon, "p1", true), &Surface::default());
    assert_eq!(first.ended.join().unwrap(), Ended::Detached(proto::DetachReason::TakenOver));

    expect(&mut control, close_request("p1"), proto::Outcome::Done);
    assert_eq!(second.ended.join().unwrap(), Ended::Detached(proto::DetachReason::Closed));
}

#[test]
fn a_pane_that_is_not_there_is_refused() {
    let daemon = Daemon::start_built();
    let refused = Attachment::open(daemon.socket_path(), "nowhere", GRID, false, "test");
    let Err(AttachError::Refused { kind: proto::AttachRefusal::NoPane, reason }) = refused else {
        panic!("an attach to no pane is refused as no pane, and got {refused:?}");
    };
    assert!(reason.contains("nowhere"), "{reason}");
}

/// A grid no terminal can have is refused as that, which says nothing about whether the pane
/// is there to be drawn.
#[test]
fn a_grid_of_no_cells_is_refused_as_a_bad_grid() {
    let daemon = Daemon::start_built();
    let mut control = daemon.connect();
    make(&mut control, running("p1", "t1", "cat"));
    let empty = proto::Grid { cols: 0, rows: 0, ..GRID };
    let refused = Attachment::open(daemon.socket_path(), "p1", empty, false, "test");
    assert!(
        matches!(refused, Err(AttachError::Refused { kind: proto::AttachRefusal::BadGrid, .. })),
        "{refused:?}"
    );
}
