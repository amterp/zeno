//! The daemon being measured, spoken to the way the app will: panes made on the control
//! connection, keys sent on the input connection.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use prost::Message;
use sha2::{Digest, Sha256};
use zeno_daemon_proto::connection;
use zeno_daemon_proto::request::Service;
use zeno_daemon_proto::{
    self as proto, ConnectionKind, answer, input_event, pane_request, placement, session_request,
    stream_message, stream_request,
};
use zeno_harness::{Control, Input};

use crate::glyph;

/// The grid every measured pane has.
pub(crate) const GRID: proto::Grid =
    proto::Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 };

/// How long the daemon may take to read a type it was sent, and a pane of it to draw.
const TYPE_START_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) struct Daemon {
    /// Held so the daemon lives as long as the run, when this run started it.
    spawned: Option<zeno_harness::Daemon>,
    socket: PathBuf,
    control: Control,
    input: Input,
    /// Unique to this run, so a daemon measured over `--socket` can already hold panes.
    prefix: String,
    made: u32,
}

impl Daemon {
    pub(crate) fn spawn(binary: &Path) -> Daemon {
        let spawned = zeno_harness::Daemon::start(binary);
        let socket = spawned.socket_path().to_path_buf();
        Daemon::with(Some(spawned), socket)
    }

    /// The same, with the pane types that only tests use.
    pub(crate) fn spawn_with_test_types(binary: &Path) -> Daemon {
        let spawned = zeno_harness::Daemon::start_with(binary, &[(zeno_harness::TEST_TYPES, "1")]);
        let socket = spawned.socket_path().to_path_buf();
        Daemon::with(Some(spawned), socket)
    }

    pub(crate) fn at(socket: &Path) -> Daemon {
        Daemon::with(None, socket.to_path_buf())
    }

    fn with(spawned: Option<zeno_harness::Daemon>, socket: PathBuf) -> Daemon {
        let control = Control::connect(&socket);
        let input = Input::connect(&socket);
        Daemon {
            spawned,
            socket,
            control,
            input,
            prefix: format!("l{}", std::process::id()),
            made: 0,
        }
    }

    /// The daemon's process, when this run started it.
    pub(crate) fn pid(&self) -> Option<u32> {
        self.spawned.as_ref().map(zeno_harness::Daemon::pid)
    }

    /// The daemon and its home. Only for a run that started it.
    pub(crate) fn spawned(&self) -> &zeno_harness::Daemon {
        self.spawned.as_ref().expect("this run started the daemon")
    }

    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }

    /// A pane of its own tab running `command`, and its name.
    pub(crate) fn pane(&mut self, command: &str) -> String {
        self.make(pane_request::Create {
            command: Some(command.to_string()),
            ..pane_request::Create::default()
        })
    }

    /// A pane of its own tab of the type `name`, and its name.
    pub(crate) fn typed_pane(&mut self, name: &str) -> String {
        self.make(pane_request::Create {
            r#type: Some(name.to_string()),
            ..pane_request::Create::default()
        })
    }

    /// Sends the type `name`, as `panes/<name>.lua` of a person's own, waits until it is there, and gives
    /// what a pane of it asks for.
    pub(crate) fn push_type(&mut self, name: &str, source: &str) -> String {
        let file = |path: String, content: &str| session_request::PluginFile {
            path,
            content: content.as_bytes().to_vec(),
            sha256: Sha256::digest(content.as_bytes()).to_vec(),
        };
        let plugin = session_request::PushedPlugin {
            source: proto::PluginSourceKind::User.into(),
            name: "user".to_string(),
            files: vec![
                file("init.lua".to_string(), ""),
                file(format!("panes/{name}.lua"), source),
            ],
            ..Default::default()
        };
        let set = session_request::Request::SetPlugins(session_request::SetPlugins {
            plugins: vec![plugin],
            pushed_by: "zeno-latency".to_string(),
            ..Default::default()
        });
        let asked =
            self.control.ask(Service::Session(proto::SessionRequest { request: Some(set) }));
        assert_eq!(asked.outcome(), proto::Outcome::Done, "a type: {}", asked.answer.reason);
        let typed = format!("user.{name}");
        // The daemon reads the types of what it was sent after it has answered.
        let deadline = Instant::now() + TYPE_START_TIMEOUT;
        loop {
            let create = pane_request::Create {
                r#type: Some(typed.clone()),
                ..pane_request::Create::default()
            };
            match self.try_make(create) {
                Ok(pane) => {
                    self.close(&pane);
                    return typed;
                }
                Err(refused) => assert!(Instant::now() < deadline, "{refused}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn make(&mut self, create: pane_request::Create) -> String {
        self.try_make(create).unwrap_or_else(|refused| panic!("making a pane: {refused}"))
    }

    /// Makes a pane, or says why the daemon refused to.
    fn try_make(&mut self, create: pane_request::Create) -> Result<String, String> {
        self.made += 1;
        let (pane, tab) =
            (format!("{}p{}", self.prefix, self.made), format!("{}t{}", self.prefix, self.made));
        let create = pane_request::Create {
            pane: pane.clone(),
            placement: Some(proto::Placement {
                r#where: Some(placement::Where::NewTab(placement::NewTab {
                    floating: None,
                    tab,
                    label: None,
                    hidden: false,
                })),
            }),
            grid: Some(GRID),
            ..create
        };
        let asked = self.control.ask(Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Create(create)),
        }));
        match asked.outcome() {
            proto::Outcome::Done => Ok(pane),
            _ => Err(asked.answer.reason),
        }
    }

    pub(crate) fn close(&mut self, pane: &str) {
        self.control.ask(Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Close(pane_request::Close {
                pane: pane.to_string(),
                ..Default::default()
            })),
        }));
    }

    /// Runs `source` as a plugin until the daemon ends.
    pub(crate) fn watch(&mut self, name: &str, source: &str) {
        let watch = session_request::Request::WatchLua(session_request::WatchLua {
            name: name.to_string(),
            source: source.to_string(),
            ..Default::default()
        });
        let asked =
            self.control.ask(Service::Session(proto::SessionRequest { request: Some(watch) }));
        assert_eq!(asked.outcome(), proto::Outcome::Done, "a plugin: {}", asked.answer.reason);
    }

    /// Types `letter` into `pane`, as a key press libghostty would carry.
    pub(crate) fn key(&mut self, pane: &str, letter: u8) {
        self.input.send(
            pane,
            input_event::Input::Key(input_event::Key {
                action: proto::KeyAction::Press.into(),
                // libghostty's key codes run a to z from 20.
                key: 20 + u32::from(letter - b'a'),
                text: char::from(letter).to_string(),
                unshifted_codepoint: u32::from(letter),
                ..input_event::Key::default()
            }),
        );
    }

    /// Types `line` into `pane` and presses Return, as `zeno pane send` does.
    pub(crate) fn send_line(&mut self, pane: &str, line: &str) {
        self.input.send(
            pane,
            input_event::Input::Send(input_event::Send {
                text: line.to_string(),
                enter: true,
                ..Default::default()
            }),
        );
    }

    /// The rows of `pane`'s screen, as the daemon's own terminal has them.
    pub(crate) fn screen(&mut self, pane: &str) -> Vec<String> {
        let total = self.read(pane, 0, 1, 0).total_rows;
        let first = total.saturating_sub(u64::from(GRID.rows));
        self.read(pane, first, GRID.rows, 0).text.lines().map(str::to_string).collect()
    }

    /// Waits for a pane whose type may still be starting.
    pub(crate) fn wait_until_it_shows(&mut self, pane: &str, text: &str) {
        let deadline = Instant::now() + TYPE_START_TIMEOUT;
        loop {
            let screen = self.screen(pane).join("\n");
            if screen.contains(text) {
                return;
            }
            assert!(Instant::now() < deadline, "no {text:?} in {pane}:\n{screen}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `pane`'s last `rows` rows that hold anything, as `zeno pane read --rows` asks for them.
    pub(crate) fn read_last(&mut self, pane: &str, rows: u32) -> proto::PaneText {
        self.read(pane, 0, 0, rows)
    }

    /// Every row `pane` keeps, a page at a time, and how many bytes they came to.
    pub(crate) fn read_whole(&mut self, pane: &str) -> usize {
        let (mut first_row, mut bytes) = (0, 0);
        loop {
            let read = self.read(pane, first_row, 0, 0);
            bytes += read.text.len();
            first_row = read.first_row + u64::from(read.rows);
            if read.rows == 0 || first_row >= read.total_rows {
                return bytes;
            }
        }
    }

    fn read(&mut self, pane: &str, first_row: u64, rows: u32, last: u32) -> proto::PaneText {
        let asked = self.control.ask(Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Read(pane_request::Read {
                pane: pane.to_string(),
                first_row,
                rows,
                last,
                turn: false,
                prompt: false,
            })),
        }));
        match asked.answer.detail {
            Some(answer::Detail::Text(text)) => text,
            other => panic!("reading {pane} answered {other:?}: {}", asked.answer.reason),
        }
    }
}

/// A pane's stream read directly, with no bridge: what the daemon's share of an echo costs.
pub(crate) struct Stream {
    /// The writing half, for credit.
    writing: UnixStream,
    /// Every message the daemon sends, read whole by a thread of its own. A read timeout on
    /// the socket itself could land partway through a frame, and every later read would then
    /// start in the middle of one.
    messages: Receiver<proto::StreamMessage>,
    /// Bytes of output frames received since the last [`Stream::take_bytes`], framing included.
    framed: u64,
}

impl Stream {
    pub(crate) fn attach(socket: &Path, pane: &str) -> Stream {
        let (mut stream, _) = connection::connect(socket, ConnectionKind::Stream, "zeno-latency")
            .unwrap_or_else(|error| {
                panic!("could not open a stream to {}: {error}", socket.display())
            });
        let attach = stream_request::Attach {
            pane: pane.to_string(),
            grid: Some(GRID),
            takeover: false,
            window: None,
        };
        let request =
            proto::StreamRequest { request: Some(stream_request::Request::Attach(attach)) };
        connection::send(&mut stream, &request).expect("attaching");
        let mut reading = stream.try_clone().expect("a stream to read");
        // Whatever the handshake left set, a read must never give up partway through a frame.
        reading.set_read_timeout(None).expect("a blocking stream");
        let (arrived, messages) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some(message)) = connection::receive::<proto::StreamMessage>(&mut reading)
            {
                if arrived.send(message).is_err() {
                    return;
                }
            }
        });
        let mut attached = Stream { writing: stream, messages, framed: 0 };
        attached.settle();
        attached
    }

    /// Reads whatever has arrived, crediting it, until nothing has for a moment.
    pub(crate) fn settle(&mut self) {
        while self.next(Duration::from_millis(50)).is_some() {}
        self.framed = 0;
    }

    /// How long until `letter` shows in the pane's output, timed from `from`.
    pub(crate) fn wait_for(&mut self, letter: u8, from: Instant, timeout: Duration) -> Option<f64> {
        self.wait_until(|bytes| glyph::shows(bytes, letter), from, timeout)
    }

    /// The same for `text`, which one message holds whole.
    pub(crate) fn wait_for_text(
        &mut self,
        text: &str,
        from: Instant,
        timeout: Duration,
    ) -> Option<f64> {
        let shows = |bytes: &[u8]| String::from_utf8_lossy(&glyph::text(bytes)).contains(text);
        self.wait_until(shows, from, timeout)
    }

    fn wait_until(
        &mut self,
        shows: impl Fn(&[u8]) -> bool,
        from: Instant,
        timeout: Duration,
    ) -> Option<f64> {
        let deadline = from + timeout;
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            if let Some(bytes) = self.next(left)?
                && shows(&bytes)
            {
                return Some(from.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }

    pub(crate) fn take_bytes(&mut self) -> u64 {
        std::mem::take(&mut self.framed)
    }

    /// The next message's output, crediting it; `Some(None)` for anything else.
    #[allow(clippy::option_option)]
    fn next(&mut self, within: Duration) -> Option<Option<Vec<u8>>> {
        let message = self.messages.recv_timeout(within).ok()?;
        let framed = 4 + message.encoded_len() as u64;
        match message.message {
            Some(stream_message::Message::Output(bytes)) => {
                self.framed += framed;
                let credit = stream_request::Credit { bytes: bytes.len() as u64 };
                let request =
                    proto::StreamRequest { request: Some(stream_request::Request::Credit(credit)) };
                let _ = connection::send(&mut self.writing, &request);
                Some(Some(bytes))
            }
            _ => Some(None),
        }
    }
}
