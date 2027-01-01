//! One run of a pane's program.

use std::collections::BTreeSet;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd as _;
use std::process::{ChildStderr, ChildStdin, ChildStdout, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_lua::pane_code::{Answer, KeySteps, Told, Update};
use zeno_pane_program::{Driver, HandledKey, Machine};
use zeno_rows::{JsonMap, Size};

use super::lines::{Line, Lines};
use super::requests::Requests;
use super::{Keeper, ProgramCode};
use crate::clock;
use crate::pane_view::Sink as _;
use crate::programs::{self, Group, POLL_INTERVAL, fd_of, nonblocking, wait_pipes};

/// The longest line that a program may write, which carries a file of 4 MiB as base64.
pub(super) const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// The most of a line on stderr that the log keeps.
const MAX_LOG_LINE_BYTES: usize = 4 * 1024;
/// How many lines of stderr the log takes in a second from one program.
const LOG_LINES_A_SECOND: usize = 100;
/// The pane is drawn at most this often, whatever the program writes.
const DRAW_EVERY: Duration = Duration::from_millis(16);
/// How long messages may wait with the program reading nothing before the pane says so. Like
/// every `Instant`, it stands still while the machine sleeps.
const ANSWERS_WITHIN: Duration = Duration::from_secs(5);
/// How long a program has to end once it is told to.
const ENDS_WITHIN: Duration = Duration::from_secs(2);
/// How often to look whether the program has exited with its pipes held open by what it started.
const LOOKS_EVERY: Duration = Duration::from_secs(5);
const READ_BYTES: usize = 64 * 1024;
/// How many names that Zeno does not know are logged in one run.
const MOST_UNKNOWN: usize = 100;

/// A process with its pipes.
pub(super) struct Process {
    group: Group,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    started: Instant,
}

/// Starts the program, or says why it cannot be.
pub(super) fn start(code: &ProgramCode, pane: &str, machine: &Machine) -> Result<Process, String> {
    let mut argv = code.file.command.clone();
    if let Some(beside) = argv[0].strip_prefix("./") {
        let Some(directory) = &code.directory else {
            return Err(format!(
                "{} is in the plugin's directory, which {} does not have. Put the program on the \
                 PATH there, or set `run_on = \"workstation\"` in the type's file",
                argv[0], machine.name
            ));
        };
        argv[0] = directory.join(beside).to_string_lossy().into_owned();
    }
    let environment = code.programs.environment().ok_or("The daemon is stopping")?;
    let own = code.programs.names_zeno(pane);
    let home = Some(machine.home.as_str()).filter(|home| !home.is_empty());
    let mut command = programs::command(&argv, home, &own, &environment);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let started = clock::machine_now();
    let child = command.spawn().map_err(|error| {
        let why = programs::launch_error(&error, &argv, home, &own, &environment);
        format!("On {}: {why}", machine.name)
    })?;
    let mut group = Group::new(child);
    let (stdin, stdout, stderr) =
        (group.child.stdin.take(), group.child.stdout.take(), group.child.stderr.take());
    for fd in [fd_of(stdin.as_ref()), fd_of(stdout.as_ref()), fd_of(stderr.as_ref())] {
        nonblocking(fd).map_err(|error| format!("The program's pipes cannot be used: {error}"))?;
    }
    Ok(Process { group, stdin, stdout, stderr, started })
}

/// A run that ended by itself, and the pane as it left it.
pub(super) struct Exited {
    /// What ended it, as a sentence without its full stop.
    pub(super) how: String,
    pub(super) lasted: Duration,
    pub(super) fields: JsonMap,
    pub(super) focus: Option<String>,
    pub(super) size: Option<Size>,
    pub(super) on_screen: bool,
    pub(super) answers: Vec<Answer>,
}

pub(super) struct Run<'a> {
    keeper: &'a Keeper,
    process: Process,
    driver: Driver,
    requests: Requests,
    size: Option<Size>,
    on_screen: bool,
    messages: Lines,
    complaints: Lines,
    /// The line that the program is to read next, and how much of it has left.
    writing: Vec<u8>,
    written: usize,
    /// When the program last read something, or had nothing to read.
    read_at: Instant,
    /// The pane says that the program does not answer.
    is_silent: bool,
    drawn_at: Option<Instant>,
    /// When the program is ended by force. Set once it was told to close, or has closed a pipe.
    ends_by: Option<Instant>,
    /// The pane no longer hears what the program does.
    is_closed: bool,
    /// The error that was said last, which is not said again while it repeats.
    said: Option<String>,
    unknown: BTreeSet<String>,
    last_complaint: Option<String>,
    log_second: Instant,
    logged: usize,
}

impl<'a> Run<'a> {
    pub(super) fn new(
        keeper: &'a Keeper,
        process: Process,
        driver: Driver,
        requests: Requests,
        size: Option<Size>,
        on_screen: bool,
    ) -> Run<'a> {
        let now = process.started;
        Run {
            keeper,
            process,
            driver,
            requests,
            size,
            on_screen,
            messages: Lines::new(MAX_LINE_BYTES),
            complaints: Lines::new(MAX_LOG_LINE_BYTES),
            writing: Vec::new(),
            written: 0,
            read_at: now,
            is_silent: false,
            drawn_at: None,
            ends_by: None,
            is_closed: false,
            said: None,
            unknown: BTreeSet::new(),
            last_complaint: None,
            log_second: now,
            logged: 0,
        }
    }

    /// Runs the program to its end. None when the pane was done with it first.
    pub(super) fn run(mut self) -> Option<Exited> {
        let mut bytes = vec![0; READ_BYTES];
        loop {
            self.hear();
            self.requests.go_on(&mut self.driver);
            self.draw();
            self.fill();
            if self.is_over() {
                return self.end();
            }
            let wait = self.wait();
            let writes = if self.writing.is_empty() { 0 } else { libc::POLLOUT };
            let Process { stdin, stdout, stderr, .. } = &self.process;
            let pipe = |fd, events| libc::pollfd { fd, events, revents: 0 };
            let mut pipes = [
                pipe(self.keeper.hears.as_raw_fd(), libc::POLLIN),
                pipe(fd_of(stdin.as_ref()), writes),
                pipe(fd_of(stdout.as_ref()), libc::POLLIN),
                pipe(fd_of(stderr.as_ref()), libc::POLLIN),
            ];
            if let Err(error) = wait_pipes(&mut pipes, wait) {
                log::warn(
                    "daemon.pane_program.poll_failed",
                    fields! {
                        "pane" => &self.keeper.pane,
                        "error" => error.to_string(),
                        "impact" => "the pane's program is ended and started again",
                        "check" => "whether the daemon is out of file descriptors",
                    },
                );
                self.ends_by = Some(clock::machine_now());
                continue;
            }
            let [hears, stdin, stdout, stderr] = pipes.map(|pipe| pipe.revents);
            if hears != 0 {
                self.keeper.hear_wakes();
            }
            if stderr != 0 {
                self.read_complaints(&mut bytes);
            }
            if stdout != 0 {
                self.read_messages(&mut bytes);
            }
            if stdin & libc::POLLOUT != 0 && stdin & (libc::POLLERR | libc::POLLHUP) == 0 {
                self.write();
            } else if stdin != 0 {
                self.stop_writing();
            }
        }
    }

    fn hear(&mut self) {
        loop {
            let told = self.keeper.mail.told().pop_front();
            let Some(told) = told else { return };
            if self.is_closed {
                continue;
            }
            match told {
                Told::Closing { .. } => {
                    self.is_closed = true;
                    self.requests.end();
                    self.ends_by = Some(clock::machine_now() + ENDS_WITHIN);
                }
                Told::Resized(size) => self.size = Some(size),
                Told::OnScreen(on_screen) => {
                    self.on_screen = on_screen;
                    self.requests.on_screen(on_screen);
                }
                _ => {}
            }
            if let Err(wrong) = self.driver.tell(told) {
                self.complain(wrong);
            }
            self.complain_of_input();
        }
    }

    /// Gives the pane what the program said, unless it was given something just now.
    fn draw(&mut self) {
        match self.until_drawn() {
            Some(Duration::ZERO) => {}
            Some(_) => return,
            None => return self.time_key(clock::machine_now()),
        }
        if let Some(update) = self.driver.update_pane() {
            let drawn = clock::machine_now();
            self.drawn_at = Some(drawn);
            self.keeper.view.update(update);
            self.time_key(drawn);
            if self.is_silent {
                self.say_silent();
            } else {
                self.keeper.view.works_again();
            }
        }
        if let Some(wrong) = self.driver.wrong_frame() {
            self.complain(wrong);
        }
    }

    /// Says how long the last key took, whose rows were made at `drawn`.
    fn time_key(&mut self, drawn: Instant) {
        if let Some(HandledKey { came, told, handled }) = self.driver.handled_key() {
            let done = clock::machine_now();
            self.keeper.view.key_done(KeySteps::between([came, told, handled, drawn, done]));
        }
    }

    /// How long what the pane should now hold waits. None when it holds that, and when it is closed.
    fn until_drawn(&self) -> Option<Duration> {
        if self.is_closed {
            return None;
        }
        if self.driver.has_news() {
            return Some(Duration::ZERO);
        }
        let since = self.drawn_at.map_or(DRAW_EVERY, |at| at.elapsed());
        self.driver.is_changed().then(|| DRAW_EVERY.saturating_sub(since))
    }

    /// Takes the next message to write, once the one before has left.
    fn fill(&mut self) {
        if !self.writing.is_empty() || self.process.stdin.is_none() {
            return;
        }
        if let Some(line) = self.driver.next_line() {
            self.writing = line.into_bytes();
            self.writing.push(b'\n');
            self.read_at = clock::machine_now();
        } else if self.is_closed {
            // The program has heard everything, and the end of its stdin says so.
            self.process.stdin = None;
        }
    }

    fn write(&mut self) {
        let Some(stdin) = &mut self.process.stdin else { return };
        match stdin.write(&self.writing[self.written..]) {
            Ok(0) => {}
            Ok(written) => {
                self.written += written;
                self.read_at = clock::machine_now();
                if self.written == self.writing.len() {
                    self.writing.clear();
                    self.written = 0;
                    self.driver.line_is_written();
                }
                if std::mem::take(&mut self.is_silent) {
                    self.driver.draw_again();
                }
            }
            Err(error) if is_not_now(&error) => {}
            Err(_) => self.stop_writing(),
        }
    }

    /// The program closed its stdin, so it hears nothing more.
    fn stop_writing(&mut self) {
        self.process.stdin = None;
        self.writing.clear();
        self.written = 0;
        self.ends_by.get_or_insert_with(|| clock::machine_now() + ENDS_WITHIN);
    }

    fn read_messages(&mut self, bytes: &mut [u8]) {
        let Some(stdout) = &mut self.process.stdout else { return };
        let lines = match stdout.read(bytes) {
            Ok(0) => {
                self.process.stdout = None;
                self.ends_by.get_or_insert_with(|| clock::machine_now() + ENDS_WITHIN);
                self.messages.end().into_iter().collect()
            }
            Ok(read) => self.messages.read(&bytes[..read]),
            Err(error) if is_not_now(&error) => return,
            Err(_) => {
                self.process.stdout = None;
                Vec::new()
            }
        };
        if self.is_closed {
            return;
        }
        for Line { bytes, is_too_long } in lines {
            if is_too_long {
                let mib = MAX_LINE_BYTES / 1024 / 1024;
                self.complain(format!("A line from the program is longer than {mib} MiB"));
            } else if !bytes.trim_ascii().is_empty() {
                match self.driver.read(&bytes) {
                    Ok(wants) => {
                        self.said = None;
                        self.requests.take(&mut self.driver, wants);
                    }
                    Err(wrong) => self.complain(wrong),
                }
                self.complain_of_input();
                // Somebody waits for this, and reads the fields as this message leaves them.
                if self.driver.has_news() {
                    self.draw();
                }
            }
        }
        self.log_unknown();
    }

    /// Says what was wrong with an input that had waited for what was just told or read.
    fn complain_of_input(&mut self) {
        if let Some(wrong) = self.driver.wrong_input() {
            self.complain(wrong);
        }
    }

    /// Says what is wrong with the program, in its pane and in the plugin's log.
    fn complain(&mut self, wrong: String) {
        if self.said.as_ref() == Some(&wrong) {
            return;
        }
        log::warn(
            "plugin.pane_program.wrong",
            fields! {
                "plugin" => &self.keeper.code.plugin.name,
                "type" => &self.keeper.code.program.pane_type,
                "pane" => &self.keeper.pane,
                "error" => &wrong,
                "impact" => "the message or the input that this is about changed nothing, or the \
                             rows stay as they were, and the pane says so",
                "check" => "`zeno docs pane-programs`, and its `--schema`",
            },
        );
        self.draw_now();
        let notice = Some(wrong.clone());
        self.keeper.view.update(Update { notice, ..Update::default() });
        self.said = Some(wrong);
    }

    /// Draws what waits first, since rows that come later would take away what is said next.
    fn draw_now(&mut self) {
        self.drawn_at = None;
        self.draw();
    }

    fn say_silent(&self) {
        let (name, after) = (self.keeper.code.name(), ANSWERS_WITHIN.as_secs());
        let why = format!("{name} does not answer. It has read nothing for {after} s");
        self.keeper.view.failed(why);
    }

    fn log_unknown(&mut self) {
        for name in self.driver.unknown_names() {
            if self.unknown.len() < MOST_UNKNOWN && self.unknown.insert(name.clone()) {
                log::info(
                    "plugin.pane_program.unknown_name",
                    fields! {
                        "plugin" => &self.keeper.code.plugin.name,
                        "type" => &self.keeper.code.program.pane_type,
                        "pane" => &self.keeper.pane,
                        "name" => name,
                        "impact" => "this Zeno does not know it and ignored it",
                        "check" => "whether it is misspelled, or is from a later version",
                    },
                );
            }
        }
    }

    fn read_complaints(&mut self, bytes: &mut [u8]) {
        let Some(stderr) = &mut self.process.stderr else { return };
        let lines = match stderr.read(bytes) {
            Ok(read) if read > 0 => self.complaints.read(&bytes[..read]),
            Err(error) if is_not_now(&error) => return,
            _ => {
                self.process.stderr = None;
                self.complaints.end().into_iter().collect()
            }
        };
        for Line { bytes, .. } in lines {
            let text = String::from_utf8_lossy(&bytes).trim_end().to_string();
            if !text.is_empty() {
                self.log_complaint(&text);
                self.last_complaint = Some(text);
            }
        }
    }

    fn log_complaint(&mut self, text: &str) {
        if self.log_second.elapsed() >= Duration::from_secs(1) {
            self.log_second = clock::machine_now();
            self.logged = 0;
        }
        self.logged += 1;
        let text = match self.logged {
            1..=LOG_LINES_A_SECOND => text,
            more if more == LOG_LINES_A_SECOND + 1 => "(more lines in this second were left out)",
            _ => return,
        };
        log::info(
            "plugin.print",
            fields! {
                "plugin" => &self.keeper.code.plugin.name,
                "type" => &self.keeper.code.program.pane_type,
                "pane" => &self.keeper.pane,
                "text" => text,
            },
        );
    }

    /// How long to wait for a pipe before there is something else to do.
    fn wait(&mut self) -> Option<Duration> {
        let now = clock::machine_now();
        let mut wait = self.until_drawn();
        let mut at_most = |left: Duration| wait = Some(wait.map_or(left, |wait| wait.min(left)));
        if self.ends_by.is_some() {
            at_most(POLL_INTERVAL);
            return wait;
        }
        at_most(LOOKS_EVERY);
        if self.writing.is_empty() || self.is_silent {
            return wait;
        }
        let left = ANSWERS_WITHIN.saturating_sub(now.saturating_duration_since(self.read_at));
        if left == Duration::ZERO {
            self.is_silent = true;
            self.say_silent();
        } else {
            at_most(left);
        }
        wait
    }

    fn is_over(&mut self) -> bool {
        let has_exited = self.process.group.has_exited();
        // What it started can hold its pipes open, so their end may never come.
        if has_exited && self.ends_by.is_none() {
            self.ends_by = Some(clock::machine_now() + POLL_INTERVAL);
        }
        let Some(ends_by) = self.ends_by else { return false };
        let is_read = self.process.stdout.is_none() || self.is_closed;
        (is_read && has_exited) || clock::machine_now() >= ends_by
    }

    fn end(mut self) -> Option<Exited> {
        let was_running = !self.process.group.has_exited();
        // Before the program is reaped, so that whatever it started ends with it.
        self.process.group.kill();
        let status = self.process.group.wait();
        if !self.is_closed {
            self.read_complaints(&mut vec![0; READ_BYTES]);
            self.draw_now();
        }
        let how = if was_running {
            format!("{} closed its stdin or stdout", self.keeper.code.name())
        } else {
            self.how(status)
        };
        let lasted = self.process.started.elapsed();
        let (fields, focus, answers) = self.driver.end(&how);
        let (size, on_screen) = (self.size, self.on_screen);
        let exited = Exited { how, lasted, fields, focus, size, on_screen, answers };
        (!self.is_closed).then_some(exited)
    }

    fn how(&self, status: io::Result<ExitStatus>) -> String {
        use std::os::unix::process::ExitStatusExt as _;
        let name = self.keeper.code.name();
        let ended = match status.ok().map(|status| (status.code(), status.signal())) {
            Some((Some(code), _)) => format!("{name} ended with exit status {code}"),
            Some((None, Some(signal))) => format!("{name} was ended by signal {signal}"),
            _ => format!("{name} ended"),
        };
        match &self.last_complaint {
            Some(said) => format!("{ended}: {said}"),
            None => ended,
        }
    }
}

fn is_not_now(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}
