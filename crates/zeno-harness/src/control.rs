//! A control connection as a test drives one: ask, and see what came back first.
//!
//! Not the client Zeno ships (`zeno-daemon-client`, a later card). A test wants to see every
//! message in the order the daemon sent it, including the events that arrived before an answer,
//! which a real client folds away.

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use zeno_daemon_proto::connection::{self, HandshakeError};
use zeno_daemon_proto::{self as proto, ConnectionKind, control_message, request::Service};

use crate::readable::readable_before;
use crate::until::{PATIENCE, wait_over};

/// A welcomed control connection.
#[derive(Debug)]
pub struct Control {
    stream: UnixStream,
    welcome: proto::Welcome,
    next_id: u64,
    /// The daemon's log records this connection follows, set apart as they arrive so they never
    /// stand between a test and the answer or event it waits for.
    logged: Vec<proto::LogLine>,
}

/// An answer, and the events that arrived on the connection before it.
#[derive(Debug)]
pub struct Asked {
    pub answer: proto::Answer,
    pub events: Vec<proto::Event>,
}

impl Asked {
    /// The answer's outcome, as the enum rather than its number.
    pub fn outcome(&self) -> proto::Outcome {
        self.answer.outcome()
    }
}

impl Control {
    /// Connects and says hello, panicking if the daemon will not talk.
    pub fn connect(socket: &Path) -> Control {
        Control::try_connect(socket).unwrap_or_else(|error| {
            panic!("could not open a control connection to {}: {error}", socket.display())
        })
    }

    pub fn try_connect(socket: &Path) -> Result<Control, HandshakeError> {
        let (stream, welcome) = connection::connect(socket, ConnectionKind::Control, "harness")?;
        Ok(Control { stream, welcome, next_id: 0, logged: Vec::new() })
    }

    /// Connects as a window from the release that spoke protocol 1.`minor`.
    pub fn connect_at_minor(socket: &Path, minor: u32) -> Control {
        let mut stream = UnixStream::connect(socket).expect("connect to the daemon");
        let hello = proto::Hello {
            protocol: Some(proto::Version { minor, ..proto::version::PROTOCOL }),
            kind: ConnectionKind::Control.into(),
            client: "older release".to_string(),
        };
        connection::send(&mut stream, &hello).expect("send the hello");
        let answered = connection::receive::<proto::HelloAnswer>(&mut stream);
        match answered.ok().flatten().and_then(|answered| answered.answer) {
            Some(proto::hello_answer::Answer::Welcome(welcome)) => {
                Control { stream, welcome, next_id: 0, logged: Vec::new() }
            }
            other => panic!("the daemon did not welcome 1.{minor}: {other:?}"),
        }
    }

    pub fn welcome(&self) -> &proto::Welcome {
        &self.welcome
    }

    /// Sends a request without waiting, and returns its id.
    pub fn send(&mut self, service: Service) -> u64 {
        self.next_id += 1;
        let request = proto::Request { id: self.next_id, service: Some(service) };
        connection::send(&mut self.stream, &request)
            .unwrap_or_else(|error| panic!("could not send a request to the daemon: {error}"));
        self.next_id
    }

    /// Sends a request and reads until its answer, keeping the events that came first.
    pub fn ask(&mut self, service: Service) -> Asked {
        let deadline = Instant::now() + PATIENCE;
        let again = service.clone();
        let mut asked = self.ask_once(service);
        // A daemon answers before its plugins have loaded, and says so of a type of theirs.
        while asked.answer.reason.contains("The plugins are still loading")
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
            asked = self.ask_once(again.clone());
        }
        asked
    }

    fn ask_once(&mut self, service: Service) -> Asked {
        let id = self.send(service);
        let sent = Instant::now();
        let mut events = Vec::new();
        loop {
            match self.next_message(PATIENCE) {
                Some(control_message::Message::Event(event)) => events.push(event),
                Some(control_message::Message::Answer(answer)) if answer.id == id => {
                    wait_over(format_args!("the answer to request {id}"), sent.elapsed(), PATIENCE);
                    return Asked { answer, events };
                }
                Some(control_message::Message::Answer(answer)) => {
                    panic!("an answer to request {} arrived while waiting for {id}", answer.id)
                }
                Some(control_message::Message::LogLine(_)) => {
                    unreachable!("next_message sets log lines apart")
                }
                Some(control_message::Message::RunCoreAction(asked)) => {
                    panic!("core action {} arrived while waiting for request {id}", asked.asked)
                }
                Some(control_message::Message::TakeCanvasScreenshot(asked)) => {
                    panic!(
                        "canvas screenshot {} arrived while waiting for request {id}",
                        asked.asked
                    )
                }
                Some(control_message::Message::TakeWindowScreenshot(asked)) => {
                    panic!(
                        "window screenshot {} arrived while waiting for request {id}",
                        asked.asked
                    )
                }
                Some(control_message::Message::ScrollCanvas(asked)) => {
                    panic!("canvas scroll {} arrived while waiting for request {id}", asked.asked)
                }
                Some(
                    control_message::Message::PaneQuestion(_)
                    | control_message::Message::PaneQuestionWithdrawn(_),
                ) => panic!("a pane's question came or went while waiting for request {id}"),
                Some(control_message::Message::CanvasEvent(_)) => {
                    panic!("a canvas event arrived while waiting for request {id}")
                }
                Some(
                    control_message::Message::NavigateCanvas(_)
                    | control_message::Message::OpenUrl(_),
                ) => panic!("a window ask arrived while waiting for request {id}"),
                Some(
                    control_message::Message::Overlays(_)
                    | control_message::Message::OverlayFeedback(_),
                ) => panic!("an overlay message arrived while waiting for request {id}"),
                None => panic!(
                    "request {id} was not answered within {PATIENCE:?}; {} events arrived",
                    events.len()
                ),
            }
        }
    }

    /// The next event, which has to arrive within the suite's patience.
    pub fn next_event(&mut self) -> proto::Event {
        let began = Instant::now();
        match self.next_message(PATIENCE) {
            Some(control_message::Message::Event(event)) => {
                wait_over("the next event", began.elapsed(), PATIENCE);
                event
            }
            Some(control_message::Message::Answer(answer)) => {
                panic!("expected an event and got the answer to request {}", answer.id)
            }
            Some(control_message::Message::LogLine(_)) => {
                unreachable!("next_message sets log lines apart")
            }
            Some(control_message::Message::RunCoreAction(asked)) => {
                panic!("expected an event and got core action {}", asked.asked)
            }
            Some(control_message::Message::TakeCanvasScreenshot(asked)) => {
                panic!("expected an event and got canvas screenshot {}", asked.asked)
            }
            Some(control_message::Message::TakeWindowScreenshot(asked)) => {
                panic!("expected an event and got window screenshot {}", asked.asked)
            }
            Some(control_message::Message::ScrollCanvas(asked)) => {
                panic!("expected an event and got canvas scroll {}", asked.asked)
            }
            Some(
                control_message::Message::PaneQuestion(_)
                | control_message::Message::PaneQuestionWithdrawn(_),
            ) => panic!("expected an event and a pane's question came or went"),
            Some(control_message::Message::CanvasEvent(_)) => {
                panic!("expected a numbered event and got a canvas event")
            }
            Some(
                control_message::Message::NavigateCanvas(_) | control_message::Message::OpenUrl(_),
            ) => panic!("expected an event and got a window ask"),
            Some(
                control_message::Message::Overlays(_)
                | control_message::Message::OverlayFeedback(_),
            ) => panic!("expected a numbered event and got an overlay message"),
            None => panic!("no event arrived within {PATIENCE:?}"),
        }
    }

    /// The next `core.` action handed to this connection, passing over the events before it,
    /// or `None` if none arrives within `within`.
    pub fn next_core_action(&mut self, within: Duration) -> Option<proto::RunCoreAction> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next_message(left)? {
                control_message::Message::RunCoreAction(asked) => return Some(asked),
                control_message::Message::Answer(answer) => {
                    panic!(
                        "an answer to request {} arrived while waiting for a core action",
                        answer.id
                    )
                }
                control_message::Message::Event(_)
                | control_message::Message::LogLine(_)
                | control_message::Message::CanvasEvent(_)
                | control_message::Message::TakeCanvasScreenshot(_)
                | control_message::Message::TakeWindowScreenshot(_)
                | control_message::Message::ScrollCanvas(_)
                | control_message::Message::NavigateCanvas(_)
                | control_message::Message::OpenUrl(_)
                | control_message::Message::Overlays(_)
                | control_message::Message::OverlayFeedback(_)
                | control_message::Message::PaneQuestion(_)
                | control_message::Message::PaneQuestionWithdrawn(_) => {}
            }
        }
    }

    /// The next ask to move a canvas's page or open a URL handed to this connection, passing over
    /// the events before it, or `None` if none arrives within `within`.
    pub fn next_window_ask(&mut self, within: Duration) -> Option<control_message::Message> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next_message(left)? {
                asked @ (control_message::Message::NavigateCanvas(_)
                | control_message::Message::OpenUrl(_)) => return Some(asked),
                control_message::Message::Answer(answer) => {
                    panic!(
                        "an answer to request {} arrived while waiting for a window ask",
                        answer.id
                    )
                }
                _ => {}
            }
        }
    }

    /// The next question of a pane's code that comes to this connection or is withdrawn from it,
    /// passing over the events before it, or `None` if there is none within `within`.
    pub fn next_pane_question(&mut self, within: Duration) -> Option<control_message::Message> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next_message(left)? {
                asked @ (control_message::Message::PaneQuestion(_)
                | control_message::Message::PaneQuestionWithdrawn(_)) => return Some(asked),
                control_message::Message::Answer(answer) => {
                    panic!(
                        "an answer to request {} arrived while waiting for a pane's question",
                        answer.id
                    )
                }
                _ => {}
            }
        }
    }

    /// The next ask for a canvas's picture handed to this connection, passing over the events
    /// before it, or `None` if none arrives within `within`.
    pub fn next_canvas_screenshot(
        &mut self,
        within: Duration,
    ) -> Option<proto::TakeCanvasScreenshot> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next_message(left)? {
                control_message::Message::TakeCanvasScreenshot(asked) => return Some(asked),
                control_message::Message::Answer(answer) => {
                    panic!(
                        "an answer to request {} arrived while waiting for a canvas screenshot",
                        answer.id
                    )
                }
                control_message::Message::Event(_)
                | control_message::Message::LogLine(_)
                | control_message::Message::CanvasEvent(_)
                | control_message::Message::RunCoreAction(_)
                | control_message::Message::TakeWindowScreenshot(_)
                | control_message::Message::ScrollCanvas(_)
                | control_message::Message::NavigateCanvas(_)
                | control_message::Message::OpenUrl(_)
                | control_message::Message::Overlays(_)
                | control_message::Message::OverlayFeedback(_)
                | control_message::Message::PaneQuestion(_)
                | control_message::Message::PaneQuestionWithdrawn(_) => {}
            }
        }
    }

    /// The next ask to scroll a canvas handed to this connection, passing over everything before
    /// it, or `None` if none arrives within `within`.
    pub fn next_canvas_scroll(&mut self, within: Duration) -> Option<proto::ScrollCanvas> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let control_message::Message::ScrollCanvas(asked) = self.next_message(left)? {
                return Some(asked);
            }
        }
    }

    /// The next ask for a window's picture handed to this connection, passing over everything
    /// before it, or `None` if none arrives within `within`.
    pub fn next_window_screenshot(
        &mut self,
        within: Duration,
    ) -> Option<proto::TakeWindowScreenshot> {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let control_message::Message::TakeWindowScreenshot(asked) =
                self.next_message(left)?
            {
                return Some(asked);
            }
        }
    }

    /// The next answer or event, or `None` if neither arrives within `within` or the daemon
    /// hung up. Log lines that arrive meanwhile are kept for [`Control::logged`].
    pub fn next_message(&mut self, within: Duration) -> Option<control_message::Message> {
        let deadline = Instant::now() + within;
        loop {
            match self.next_frame(deadline)? {
                Frame::Logged => {}
                Frame::Message(message) => return Some(*message),
            }
        }
    }

    /// The next frame to arrive before `deadline`, keeping a log line rather than returning it.
    fn next_frame(&mut self, deadline: Instant) -> Option<Frame> {
        if Instant::now() >= deadline || !readable_before(&self.stream, deadline) {
            return None;
        }
        // Something has arrived, and the daemon writes a frame whole, so the rest of it follows.
        // macOS refuses a timeout on a socket whose peer has hung up, and reading one never
        // blocks: what was sent before it hung up still arrives, then the end.
        let _ = self.stream.set_read_timeout(Some(PATIENCE));
        match connection::receive::<proto::ControlMessage>(&mut self.stream) {
            Ok(Some(proto::ControlMessage {
                message: Some(control_message::Message::LogLine(line)),
            })) => {
                self.logged.push(line);
                Some(Frame::Logged)
            }
            Ok(Some(proto::ControlMessage { message: Some(message) })) => {
                Some(Frame::Message(Box::new(message)))
            }
            Ok(Some(proto::ControlMessage { message: None }) | None) | Err(_) => None,
        }
    }

    /// The log lines that have arrived on this connection so far, reading for up to `within`
    /// more until one holds `needle`. Every line read stays here.
    pub fn logged_until(&mut self, needle: &str, within: Duration) -> &[proto::LogLine] {
        self.logged_times_until(needle, 1, within)
    }

    /// [`Control::logged_until`], until `times` lines hold `needle`.
    pub fn logged_times_until(
        &mut self,
        needle: &str,
        times: usize,
        within: Duration,
    ) -> &[proto::LogLine] {
        self.read_log_until(format_args!("{needle:?} in the daemon's log"), within, |logged| {
            logged.iter().filter(|line| line.line.contains(needle)).count() >= times
        })
    }

    /// [`Control::logged_until`], until one line satisfies `matches`.
    pub fn logged_matching_until(
        &mut self,
        mut matches: impl FnMut(&str) -> bool,
        within: Duration,
    ) -> &[proto::LogLine] {
        self.read_log_until("a line in the daemon's log", within, |logged| {
            logged.iter().any(|line| matches(&line.line))
        })
    }

    /// The log lines that have arrived so far, reading for up to `within` more until the line
    /// numbered `number` is among them. A daemon numbers its lines from 1 with no gaps, and its
    /// answer to `FollowLog` says the number of the last one it replays, so this is how a caller
    /// knows the replay has all arrived.
    pub fn logged_through(&mut self, number: u64, within: Duration) -> &[proto::LogLine] {
        self.read_log_until(format_args!("line {number} of the daemon's log"), within, |logged| {
            logged.last().is_some_and(|line| line.number >= number)
        })
    }

    /// How many lines of the log hold every one of `needles`, up to the line numbered `number`,
    /// which a held daemon's [`crate::Daemon::advance`] returns. A log that does not get that far,
    /// or that is missing its first lines, fails the test, rather than showing that something is
    /// not in it.
    pub fn count_logged(&mut self, number: u64, needles: &[&str]) -> usize {
        let logged = self.logged_through(number, PATIENCE);
        let last = logged.last().map_or(0, |line| line.number);
        assert!(last >= number, "the log was read to line {last}, and not to {number}");
        let first = logged.first().map_or(1, |line| line.number);
        assert_eq!(
            first, 1,
            "the log was read from line {first}, and what came before it is not known: a daemon \
             sends whoever starts following its log only its latest lines, so follow it sooner"
        );
        logged
            .iter()
            .filter(|line| line.number <= number)
            .filter(|line| needles.iter().all(|needle| line.line.contains(needle)))
            .count()
    }

    fn read_log_until(
        &mut self,
        what: impl std::fmt::Display,
        within: Duration,
        mut enough: impl FnMut(&[proto::LogLine]) -> bool,
    ) -> &[proto::LogLine] {
        let began = Instant::now();
        while !enough(&self.logged) {
            match self.next_frame(began + within) {
                // Not a slow wait: a test may be reading to show that nothing arrives.
                None => return &self.logged,
                Some(Frame::Logged) => {}
                Some(Frame::Message(message)) => {
                    panic!("waiting for the log, the daemon sent {message:?}")
                }
            }
        }
        wait_over(what, began.elapsed(), within);
        &self.logged
    }
}

enum Frame {
    Logged,
    Message(Box<control_message::Message>),
}
