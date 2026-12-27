//! The one writer to a pane's program.
//!
//! Keystrokes, pastes, `pane send` text and the answers to the program's own queries all reach
//! the program through one queue per pane, drained by one thread, in the order they were
//! queued. Nothing else writes to a pane's PTY. A queue that is full drops a query answer
//! rather than make the reader wait, which is what stops a program that floods output full of
//! queries while not reading its input from wedging the daemon.
//!
//! Input is encoded here, against the pane's modes as the reader last left them in
//! [`Encoding`], so encoding never waits for a parse or a replay (MIP-3 section 6, Fencil:
//! daemon-sole-pty-writer). The mouse and
//! wheel decisions are Ghostty's, from `Surface.zig`, made once by the side that writes.

use std::cell::Cell;
use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use zeno_core::diagnostics::{log, poison};
use zeno_core::fields;
use zeno_core::input::{Key, KeyAction, KeyEvent, Modifiers, OptionAsAlt, SEND_KEY_GAP};
use zeno_vt::{
    EncoderError, KeyEncoder, KeyModes, Mode, MouseAction, MouseButton, MouseEncoder, MouseEvent,
    MouseGeometry, RawKeyEvent, Screen as Active, Terminal, encode_paste, paste_is_safe,
};

use crate::clock;
use crate::effects::{Reported, Reports};
use crate::input::Receipt;
use crate::pane::{PaneIo, TypedBy};
use crate::pty::Grid;
use crate::screen::Cleared;
use crate::settle::{self, Unwritten};

/// How much may wait for a pane's program to read it.
const QUEUE_DEPTH: usize = 1024;

/// Ghostty's default `mouse-scroll-multiplier`, which the app's `scroll_multiplier` scales.
const PRECISE_MULTIPLIER: f64 = 1.0;
const DISCRETE_MULTIPLIER: f64 = 3.0;

/// A cell's height when no surface has said, so a precise scroll still moves by rows.
const FALLBACK_CELL: f64 = 16.0;

/// Something for a pane's program to read.
#[derive(Debug)]
pub(crate) enum Input {
    /// Bytes as they are: a query's answer, or a report the program asked for.
    Reply(Vec<u8>),
    /// Bytes a person typed that need no encoding, as they are: a `text:`, `csi:` or `esc:`
    /// binding's, and text an input method committed. Typed, where a reply is not.
    Bound(Vec<u8>),
    Key(OwnedKey),
    Mouse(MouseEvent),
    Wheel(Wheel),
    Paste {
        text: String,
        confirmed: bool,
    },
    /// `pane send`: text, then keys pressed one at a time, then Return if asked.
    Send {
        text: String,
        keys: Vec<KeyEvent>,
        enter: bool,
    },
    /// One key of a send, paced so the program reads it on its own (`SEND_KEY_GAP`).
    Press(KeyEvent),
    /// What the doorbell's thread types for somebody's work - a wake, the prompt a compaction is
    /// followed by - written as a send is, and told apart from it
    /// only so a pane knows whether anyone else has typed since.
    Ring {
        text: String,
        enter: bool,
    },
    /// A Return for a wake whose prompt the doorbell checked. User input may already be queued
    /// ahead of it and reach the program before this Return.
    RingReturn {
        ring_typed_at: clock::Moment,
    },
    BracketedPrompt(String),
    /// The doorbell taking back a ring of its own that nobody needs any more: Backspace pressed
    /// once for each character it typed, at a prompt seen holding that ring and nothing else.
    TakeBack {
        chars: usize,
        ring_typed_at: clock::Moment,
    },
    /// A line the daemon types for itself rather than for anyone's work - a pane's name typed into
    /// its agent's session, or its Return pressed again: written as a ring is, and told apart so
    /// that the turn it starts in the agent is not taken for the agent's last answer.
    Chore {
        text: String,
        enter: bool,
    },
    /// A compaction with only its focus inside the bracketed paste.
    CompactFocus {
        prefix: String,
        focus: String,
    },
    RestartLine {
        text: String,
        written: Option<SyncSender<RestartWrite>>,
    },
    Focus(bool),
    /// The predecessor drains writes before sending prompt ownership to the successor. Dropping
    /// the sender on rollback releases the writer. Sending on it retires the writer.
    HandoffWriter {
        parked: Sender<()>,
        resume: Receiver<()>,
    },
    /// A full reset of the terminal, as Ghostty's `reset` does: the surface and the daemon's
    /// copy are reset, and the program is not told.
    Reset,
    /// Ghostty's clear_screen: the daemon's terminal cleared and the surface sent the result,
    /// and a shell at its prompt sent a form feed to draw the prompt again. On the alternate
    /// screen nothing is cleared, and the program is sent the key that asked, encoded here
    /// against its modes as if no binding had taken it.
    ClearScreen {
        key: Option<OwnedKey>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RestartWrite {
    Written,
    ShellAway,
}

impl Input {
    /// What a clear sends the program after it: a form feed, for a shell cleared at its prompt
    /// to draw the prompt again, and on the alternate screen the key that asked. That key is
    /// typed like any other, so its echo is not read as the program at work.
    pub(crate) fn after_clear(cleared: Cleared, key: Option<OwnedKey>) -> Option<Input> {
        match cleared {
            Cleared::AtPrompt => Some(Input::Reply(vec![0x0c])),
            Cleared::Alternate => key.map(Input::Key),
            Cleared::Elsewhere | Cleared::Deferred => None,
        }
    }

    /// Whether this is someone's input, which a program echoes. A reply answers the program
    /// itself, and a focus report, a reset and a clear are not typed.
    fn is_typed(&self) -> bool {
        matches!(
            self,
            Input::Bound(_)
                | Input::Key(_)
                | Input::Mouse(_)
                | Input::Wheel(_)
                | Input::Paste { .. }
                | Input::Send { .. }
                | Input::Press(_)
                | Input::Ring { .. }
                | Input::RingReturn { .. }
                | Input::BracketedPrompt(_)
                | Input::TakeBack { .. }
                | Input::Chore { .. }
                | Input::CompactFocus { .. }
                | Input::RestartLine { .. }
        )
    }

    /// Who typed it, as a prompt; none for the pointer's, which prompts nobody unless the wheel
    /// is sent as arrow keys.
    fn typed_by(&self) -> Option<TypedBy> {
        match self {
            _ if self.is_pointer() => None,
            Input::Chore { .. } | Input::CompactFocus { .. } | Input::RestartLine { .. } => {
                Some(TypedBy::Chore)
            }
            Input::Ring { .. }
            | Input::RingReturn { .. }
            | Input::BracketedPrompt(_)
            | Input::TakeBack { .. } => Some(TypedBy::Doorbell),
            _ => Some(TypedBy::Someone),
        }
    }

    /// Whether somebody typed this at the keyboard, or `pane send` did: what can answer a dialog.
    /// Not a paste, the pointer's, or the doorbell's, which never types at a dialog.
    fn is_keyed(&self) -> bool {
        matches!(self, Input::Bound(_) | Input::Key(_) | Input::Send { .. } | Input::Press(_))
    }

    /// Whether this is the pointer's: a click, a drag, a move or a wheel turn.
    fn is_pointer(&self) -> bool {
        matches!(self, Input::Mouse(_) | Input::Wheel(_))
    }

    /// Whether this presses or releases a mouse button, which the writer counts.
    fn is_button(&self) -> bool {
        matches!(self, Input::Mouse(event) if event.action != MouseAction::Motion)
    }

    /// Whether this is text somebody other than the doorbell typed: what can sit in an agent's
    /// prompt beside a ring, where a Return would send it. The pointer puts no text there.
    fn is_someones_text(&self) -> bool {
        matches!(
            self,
            Input::Bound(_)
                | Input::Key(_)
                | Input::Paste { .. }
                | Input::Send { .. }
                | Input::Press(_)
        )
    }

    pub(crate) fn has_prompt_text(&self) -> bool {
        match self {
            Input::Key(key) if key.action != KeyAction::Release => {
                key.text.chars().any(|ch| !ch.is_control())
            }
            Input::Bound(bytes) => bytes.first().is_some_and(|byte| !byte.is_ascii_control()),
            Input::Paste { text, .. } | Input::Send { text, .. } => !text.is_empty(),
            _ => false,
        }
    }

    /// Whether a healthy pane paints something once this is written: text, a paste, a Return or a
    /// reset. Any other key may rightly change nothing on screen, as an Esc with nothing to close.
    pub(crate) fn should_paint(&self) -> bool {
        const CHORD: u16 = Modifiers::CONTROL.0 | Modifiers::ALT.0 | Modifiers::SUPER.0;
        match self {
            Input::Key(key) if key.modifiers & CHORD != 0 || key.action == KeyAction::Release => {
                false
            }
            Input::Key(key)
                if [Key::Enter, Key::NumpadEnter].map(zeno_vt::key_code).contains(&key.code) =>
            {
                true
            }
            Input::Key(_) | Input::Paste { .. } => self.has_prompt_text(),
            Input::Bound(bytes) => bytes == b"\r" || self.has_prompt_text(),
            Input::Reset => true,
            _ => false,
        }
    }

    /// Whether accepting bytes from this input updates `Pane.last_input_at_ms`: interactive or
    /// programmatic input (keyboard, bound text/IME, paste, `pane send`, doorbell wake),
    /// excluding terminal query replies, focus events, resets, pointer motion/clicks, and
    /// internal daemon chores.
    pub(crate) fn counts_as_accepted_input(&self) -> bool {
        matches!(
            self,
            Input::Bound(_)
                | Input::Key(_)
                | Input::Paste { .. }
                | Input::Send { .. }
                | Input::Press(_)
                | Input::Ring { .. }
                | Input::RingReturn { .. }
                | Input::BracketedPrompt(_)
        )
    }

    /// What is written for this input, in order, and whether each waits out `SEND_KEY_GAP` first.
    ///
    /// A send with no keys is one write, its text and its Return together, which is how a
    /// harness has been measured taking a slash command at its prompt; one with keys is its
    /// text, then each key alone, then its Return alone, since a Return after keys belongs to
    /// whatever they opened.
    fn writes(self) -> Vec<(Input, bool)> {
        match self {
            Input::Send { text, keys, enter } if !keys.is_empty() => {
                let text = (!text.is_empty())
                    .then(|| (Input::Send { text, keys: Vec::new(), enter: false }, false));
                let enter = enter.then(|| KeyEvent::press(Key::Enter));
                text.into_iter()
                    .chain(keys.into_iter().chain(enter).map(|key| (Input::Press(key), true)))
                    .collect()
            }
            input => vec![(input, false)],
        }
    }
}

/// Whether keyed input, as written, is a Return or an Esc - alone, or a Return ending a line -
/// which may answer a dialog. Arrows, Tab, letters and digits do not count: a person typing into a
/// dialog's text field would otherwise read as answering it at every key. Each key's legacy
/// encoding and the kitty keyboard protocol's are both read, since a harness may ask for either.
fn answers(bytes: &[u8]) -> bool {
    submits(bytes) || bytes == b"\x1b" || bytes == b"\x1b[27u"
}

fn submits(bytes: &[u8]) -> bool {
    bytes.ends_with(b"\r") || bytes.ends_with(b"\x1b[13u")
}

/// How long a paced write waits, given when the pane was last written to.
fn pause_before(last_write: Option<Instant>, now: Instant) -> Duration {
    last_write.map_or(Duration::ZERO, |last| (last + SEND_KEY_GAP).saturating_duration_since(now))
}

/// A key as it arrives: libghostty's numbering, and the app's option-as-alt setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnedKey {
    pub(crate) action: KeyAction,
    pub(crate) code: u32,
    pub(crate) modifiers: u16,
    pub(crate) consumed_modifiers: u16,
    pub(crate) text: String,
    pub(crate) unshifted_codepoint: u32,
    pub(crate) composing: bool,
    pub(crate) option_as_alt: OptionAsAlt,
}

/// A wheel or trackpad turn, positive up and to the right as Ghostty's scroll callback takes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Wheel {
    pub(crate) dx: f64,
    pub(crate) dy: f64,
    pub(crate) precise: bool,
    pub(crate) modifiers: Modifiers,
    pub(crate) position: (f32, f32),
}

/// The pane's modes as input needs them, copied out of its terminal after each chunk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // one flag per mode
pub(crate) struct InputModes {
    pub(crate) bracketed_paste: bool,
    kitty_flags: u8,
    pub(crate) alternate_screen: bool,
    pub(crate) alternate_scroll: bool,
    pub(crate) cursor_keys: bool,
    pub(crate) mouse_tracking: bool,
    pub(crate) focus_events: bool,
    /// What the program said with XTSHIFTESCAPE, None while it has said nothing.
    pub(crate) shift_capture: Option<bool>,
}

impl InputModes {
    fn of(terminal: &Terminal) -> InputModes {
        InputModes {
            bracketed_paste: terminal.mode(Mode::BRACKETED_PASTE),
            kitty_flags: terminal.kitty_keyboard_flags(),
            alternate_screen: terminal.active_screen() == Active::Alternate,
            alternate_scroll: terminal.mode(Mode::ALT_SCROLL),
            cursor_keys: terminal.mode(Mode::CURSOR_KEYS),
            mouse_tracking: terminal.mouse_tracking(),
            focus_events: terminal.mode(Mode::FOCUS_EVENT),
            shift_capture: terminal.mouse_shift_capture(),
        }
    }
}

/// What the writer encodes against. The reader refreshes it under the pane's lock after each
/// chunk; the writer holds it only while encoding, never while writing.
#[derive(Debug)]
pub(crate) struct Encoding {
    key: KeyEncoder,
    mouse: MouseEncoder,
    modes: InputModes,
    grid: Grid,
    scroll_multiplier: f64,
}

impl Encoding {
    pub(crate) fn new(terminal: &Terminal, grid: Grid) -> Result<Encoding, EncoderError> {
        let mut encoding = Encoding {
            key: KeyEncoder::new(KeyModes::default())?,
            mouse: MouseEncoder::new()?,
            modes: InputModes::default(),
            grid,
            scroll_multiplier: 1.0,
        };
        encoding.refresh(terminal);
        Ok(encoding)
    }

    /// Takes the pane's modes from its terminal: the encoders' own (cursor and keypad modes,
    /// modifyOtherKeys, kitty flags, mouse tracking and format), and the ones the decisions
    /// here need.
    /// True when the refresh changed what XTSHIFTESCAPE says, which the pane's record carries.
    pub(crate) fn refresh(&mut self, terminal: &Terminal) -> bool {
        self.key.configure_from(terminal, OptionAsAlt::Never);
        self.mouse.configure_from(terminal);
        let before = self.modes.shift_capture;
        self.modes = InputModes::of(terminal);
        self.modes.shift_capture != before
    }

    pub(crate) fn shift_capture(&self) -> Option<bool> {
        self.modes.shift_capture
    }

    pub(crate) fn resize(&mut self, grid: Grid) {
        self.grid = grid;
    }

    pub(crate) fn set_scroll_multiplier(&mut self, multiplier: f64) {
        self.scroll_multiplier = multiplier;
    }

    fn cell(&self) -> (f64, f64) {
        let cell = |pixels: u16, cells: u16| {
            if pixels == 0 || cells == 0 {
                FALLBACK_CELL
            } else {
                f64::from(pixels) / f64::from(cells)
            }
        };
        (cell(self.grid.width_px, self.grid.cols), cell(self.grid.height_px, self.grid.rows))
    }

    fn geometry(&self) -> MouseGeometry {
        let (width, height) = self.cell();
        MouseGeometry {
            screen_pixels: (u32::from(self.grid.width_px), u32::from(self.grid.height_px)),
            // Whole pixels, which is what a surface's cells are.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            cell_pixels: (width as u32, height as u32),
            padding: (0, 0, 0, 0),
        }
    }
}

pub(crate) fn queue() -> (SyncSender<Stamped>, Receiver<Stamped>) {
    mpsc::sync_channel(QUEUE_DEPTH)
}

/// An input as the queue holds it, numbered in the order the pane took it, so that what was
/// queued before a mark in [`Discards`] can be told from what came after.
#[derive(Debug)]
pub(crate) struct Stamped {
    seq: u64,
    input: Input,
    receipt: Option<Receipt>,
    /// Dropped as it arrived, and queued only for the writer to count the buttons it presses.
    counted_only: bool,
}

impl Stamped {
    pub(crate) fn new(seq: u64, input: Input, receipt: Option<Receipt>) -> Stamped {
        Stamped { seq, input, receipt, counted_only: false }
    }

    pub(crate) fn counted_only(seq: u64, input: Input) -> Stamped {
        Stamped { seq, input, receipt: None, counted_only: true }
    }
}

/// What a pane's writer is to leave unwritten, shared by the pane and its writer.
///
/// The queue cannot be emptied from outside the writer's thread, and that thread may be waiting
/// on a program that does not read, so input is marked stale instead: what is numbered below a
/// mark is dropped as the writer comes to it.
#[derive(Debug, Default)]
pub(crate) struct Discards {
    next: AtomicU64,
    /// Pointer input below this was queued before the program stopped reading.
    pointer_before: AtomicU64,
    /// All input below this was queued before a restart emptied the pane's input.
    all_before: AtomicU64,
    /// The program has stopped reading, so pointer input is dropped as it arrives.
    stuck: AtomicBool,
    pointer_dropped: AtomicU64,
    /// The pane's agent is being restarted, so typed input is refused as it arrives: it would
    /// reach the shell ahead of the resume, or be typed into the resume's own line.
    restarting: AtomicBool,
    /// A restart has signalled the pane's agent to end, and the session has not yet seen it
    /// leave. Apart from `restarting`, which ends once the resume is typed: detection's word
    /// that the agent left can reach the session after that.
    ended_by_restart: AtomicBool,
}

impl Discards {
    /// What the pane does with `input`: queues it under the next number, or not at all.
    pub(crate) fn admit(&self, input: &Input) -> Admitted {
        if self.restarting.load(Ordering::Acquire) && input.is_typed() {
            return Admitted::Refused;
        }
        if self.stuck.load(Ordering::Acquire) && input.is_pointer() {
            self.pointer_dropped.fetch_add(1, Ordering::Relaxed);
            if input.is_button() {
                return Admitted::Counted(self.stamp());
            }
            return Admitted::Dropped;
        }
        Admitted::Stamped(self.stamp())
    }

    /// The next number, for an input queued whatever the pane is refusing.
    pub(crate) fn stamp(&self) -> u64 {
        self.next.fetch_add(1, Ordering::AcqRel)
    }

    fn is_flushed(&self, seq: u64) -> bool {
        seq < self.all_before.load(Ordering::Acquire)
    }

    fn is_stale(&self, seq: u64, input: &Input) -> bool {
        self.is_flushed(seq)
            || (input.is_pointer() && seq < self.pointer_before.load(Ordering::Acquire))
    }

    /// The pane's program has stopped reading: pointer input already queued, and any that
    /// arrives until it reads again, is dropped. A wheel turn or a click is stale within a
    /// second, and replayed later it scrolls or clicks whatever is drawn by then; once the
    /// program has ended, its shell reads the reports as typed text.
    pub(crate) fn went_stuck(&self) {
        self.stuck.store(true, Ordering::Release);
        self.pointer_before.store(self.next.load(Ordering::Acquire), Ordering::Release);
    }

    /// The program reads again, or another holds the terminal. How much pointer input was
    /// dropped meanwhile.
    pub(crate) fn reading_again(&self) -> u64 {
        self.stuck.store(false, Ordering::Release);
        self.pointer_dropped.swap(0, Ordering::AcqRel)
    }

    /// Everything queued so far is dropped, what the writer is part way through included.
    pub(crate) fn discard_all(&self) {
        self.all_before.store(self.next.load(Ordering::Acquire), Ordering::Release);
    }

    pub(crate) fn set_restarting(&self, restarting: bool) {
        self.restarting.store(restarting, Ordering::Release);
    }

    pub(crate) fn is_restarting(&self) -> bool {
        self.restarting.load(Ordering::Acquire)
    }

    pub(crate) fn set_ended_by_restart(&self, ended: bool) {
        self.ended_by_restart.store(ended, Ordering::Release);
    }

    /// Whether a restart ended the agent whose leaving is being seen now. True once per restart.
    pub(crate) fn take_ended_by_restart(&self) -> bool {
        self.ended_by_restart.swap(false, Ordering::AcqRel)
    }
}

/// What a pane does with an input it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admitted {
    Stamped(u64),
    /// Taken and dropped: pointer input for a program that has stopped reading.
    Dropped,
    /// Taken and dropped as [`Admitted::Dropped`] is, a button pressed or released, still to be
    /// queued under this number for the writer to count: dropped uncounted, a release would
    /// leave the button held, and a move past the pane's edge reported as a held button's drag.
    Counted(u64),
    /// Not taken: typed input while the pane's agent is being restarted.
    Refused,
}

/// What the writer keeps between inputs.
pub(crate) struct Writer {
    pane: String,
    serial: u64,
    encoding: Arc<Mutex<Encoding>>,
    /// For a reset, which writes to the pane's terminal rather than its program. Weak, since
    /// the pane owns this writer's queue and must be able to go.
    io: Weak<PaneIo>,
    discards: Arc<Discards>,
    reports: Reports,
    buttons_held: u8,
    scroll: Scroll,
    /// When something was last written to the pane, for the gap a key a send asked for leaves.
    last_write: Option<Instant>,
    unwritten: Unwritten,
}

/// Whether a process the kernel calls `name` is an interactive shell, which reads only a
/// carriage return as Return. A login shell's `-zsh` is one too.
fn is_shell(name: &str) -> bool {
    matches!(
        name.trim_start_matches('-'),
        "sh" | "bash" | "dash" | "zsh" | "fish" | "ksh" | "mksh" | "tcsh" | "csh"
    )
}

/// The bytes of text a program or agent sent. Not a clipboard, so never held; fenced when the
/// program asked, so a newline in it is text rather than a Return. No text is no paste: an
/// empty one is still a paste to the program, which may take a Return straight after it as part
/// of it - a Claude Code prompt was left unsubmitted that way.
fn sent_text(text: String, bracketed_paste: bool) -> Vec<u8> {
    if text.is_empty() {
        Vec::new()
    } else if bracketed_paste {
        encode_paste(&text, true)
    } else {
        text.into_bytes()
    }
}

fn restart_line(text: String, bracketed_paste: bool) -> Vec<u8> {
    // Readline may already have read bytes that the terminal flush cannot remove.
    // End of line and kill line go outside the command's bracketed paste.
    let mut bytes = b"\x05\x15".to_vec();
    bytes.extend(sent_text(text, bracketed_paste));
    bytes.push(b'\r');
    bytes
}

impl Writer {
    pub(crate) fn new(
        pane: String,
        serial: u64,
        encoding: Arc<Mutex<Encoding>>,
        io: Weak<PaneIo>,
        discards: Arc<Discards>,
        reports: Reports,
        unwritten: Unwritten,
    ) -> Writer {
        Writer {
            pane,
            serial,
            encoding,
            io,
            discards,
            reports,
            buttons_held: 0,
            scroll: Scroll::default(),
            last_write: None,
            unwritten,
        }
    }

    /// Writes everything queued for a pane until the pane lets go of its queue, or of its PTY.
    pub(crate) fn write(mut self, queued: &Receiver<Stamped>, master: &OwnedFd, wake: &OwnedFd) {
        let mut held = VecDeque::new();
        while let Some(Stamped { seq, input, mut receipt, counted_only }) =
            held.pop_front().or_else(|| queued.recv().ok())
        {
            let _taken = self.unwritten.taking();
            if counted_only || self.discards.is_stale(seq, &input) {
                // A press or release still counts, so motion after a dropped release is not
                // encoded as a drag.
                if let Input::Mouse(event) = &input {
                    self.track_buttons(event);
                }
                continue;
            }
            let input = match input {
                Input::HandoffWriter { parked, resume } => {
                    let _away = settle::away();
                    if parked.send(()).is_ok() && resume.recv().is_ok() {
                        return;
                    }
                    continue;
                }
                Input::Reset | Input::ClearScreen { .. } => {
                    let Some(input) = self.perform(input, receipt.take()) else { continue };
                    input
                }
                input => input,
            };
            for (input, paced) in input.writes() {
                if paced && !self.pace(queued, &mut held, master, wake) {
                    return;
                }
                if !self.write_one(seq, input, receipt.take(), master, wake) {
                    return;
                }
            }
        }
    }

    /// Waits out the pause before a key `pane send` presses, writing every reply that arrives
    /// meanwhile and holding anything else for after the send. False once the pane can take no
    /// more.
    ///
    /// A program waiting on the answer to a terminal query would otherwise wait out every key
    /// of a send queued before it. A reply answers the program rather than typing at it, so it
    /// cannot land in a dialog the keys are working through; what somebody types still waits,
    /// in order. The key's deadline is set when its wait begins: a program asking one query
    /// after another would otherwise keep pushing it back.
    fn pace(
        &mut self,
        queued: &Receiver<Stamped>,
        held: &mut VecDeque<Stamped>,
        master: &OwnedFd,
        wake: &OwnedFd,
    ) -> bool {
        let deadline = clock::machine_now() + pause_before(self.last_write, clock::machine_now());
        loop {
            let pause = deadline.saturating_duration_since(clock::machine_now());
            if pause.is_zero() {
                return true;
            }
            let stamped = match queued.recv_timeout(pause) {
                Ok(stamped) => stamped,
                Err(mpsc::RecvTimeoutError::Timeout) => return true,
                // Nothing more can arrive, and the send's last keys still wait their turn.
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(pause);
                    return true;
                }
            };
            let writable = !stamped.counted_only
                && matches!(stamped.input, Input::Reply(_))
                && !self.discards.is_stale(stamped.seq, &stamped.input);
            if !writable {
                held.push_back(stamped);
                continue;
            }
            let _taken = self.unwritten.taking();
            if !self.write_one(stamped.seq, stamped.input, None, master, wake) {
                return false;
            }
        }
    }

    fn skip_wake_key(&self, input: &Input) -> bool {
        let (key, ring_typed_at) = match input {
            Input::RingReturn { ring_typed_at } => ("return", *ring_typed_at),
            Input::TakeBack { ring_typed_at, .. } => ("backspace", *ring_typed_at),
            _ => return false,
        };
        let typed = self.io.upgrade().and_then(|io| io.someone_typed_at());
        if typed.is_none_or(|typed| typed < ring_typed_at) {
            return false;
        }
        log::info(
            "msg.ring.key_skipped",
            fields! { "pane" => self.pane, "key" => key, "reason" => "newer_input" },
        );
        true
    }

    /// Encodes one input and writes it. False once the pane can take no more.
    fn write_one(
        &mut self,
        seq: u64,
        input: Input,
        receipt: Option<Receipt>,
        master: &OwnedFd,
        wake: &OwnedFd,
    ) -> bool {
        if self.skip_wake_key(&input) {
            return true;
        }
        let (input, notify_written) = match input {
            Input::RestartLine { text, written } => {
                (Input::RestartLine { text, written: None }, written)
            }
            other => (other, None),
        };
        let typed = input.is_typed();
        let counts_unread = typed && !input.is_pointer();
        let counts_accepted = input.counts_as_accepted_input();
        let someones = input.is_someones_text();
        let by = input.typed_by();
        let keyed = input.is_keyed();
        let in_pane = matches!(input, Input::Key(_) | Input::Bound(_));
        // The encoding is released before the write, which can wait on a program that is
        // not reading, so the reader's refresh never waits on it.
        let (bytes, arrows) = self.encode(input);
        // An arrow key can recall an earlier prompt, whatever pressed it.
        let by = if arrows { Some(TypedBy::Someone) } else { by };
        if bytes.is_empty() {
            return true;
        }
        // Before the write and after each piece of it the program takes: a write the program
        // is slow to take is echoed piece by piece while it goes on.
        if in_pane
            && submits(&bytes)
            && let Some(io) = self.io.upgrade()
        {
            io.submitted_directly(clock::now());
        }
        let wrote_input = || {
            if typed && let Some(io) = self.io.upgrade() {
                io.wrote_input(clock::now(), someones || arrows, by);
            }
        };
        let may_answer = keyed && answers(&bytes);
        if may_answer && let Some(io) = self.io.upgrade() {
            io.answering();
        }
        if notify_written.is_none() {
            wrote_input();
        }
        let shell_away = Cell::new(false);
        let abandoned = || self.discards.is_flushed(seq) || shell_away.get();
        let write = |bytes: &[u8]| {
            let io = self.io.upgrade().ok_or(io::ErrorKind::BrokenPipe)?;
            // Hold the screen through this nonblocking write so a fast exit cannot be
            // read before the accepted interrupt is recorded.
            let interrupt = (typed && bytes == b"\x03").then(|| io.screen());
            let mut written = io.written_input();
            if io.is_closed() {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            if abandoned() {
                return Ok(0);
            }
            // The shell can start another foreground job while the resume waits in the queue.
            if notify_written.is_some()
                && io.shell().is_none_or(|shell| io.foreground_group() != Some(shell))
            {
                shell_away.set(true);
                return Ok(0);
            }
            // SAFETY: the slice is valid for reads of its length. The master is nonblocking
            // so the reader can sample the kernel count and this history under the same lock.
            let took =
                unsafe { libc::write(master.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
            if took < 0 {
                return Err(io::Error::last_os_error());
            }
            let took = took.cast_unsigned();
            if let Some(mut screen) = interrupt.filter(|_| took > 0) {
                screen.program_status.interrupted(clock::now_ms());
            }
            written.written(&bytes[..took], counts_unread);
            if counts_accepted && took > 0 {
                io.record_accepted_input(clock::now_ms());
            }
            Ok(took)
        };
        let receipt = Cell::new(receipt);
        let took_input = || {
            if let Some(receipt) = receipt.take() {
                receipt.written(&self.pane);
            }
            wrote_input();
        };
        if let Err(error) = write_all(master, wake, &bytes, write, took_input, abandoned) {
            if error.kind() != io::ErrorKind::BrokenPipe {
                log::warn(
                    "daemon.pane.write_failed",
                    fields! {
                        "pane" => self.pane,
                        "error" => error,
                        "impact" => "the pane's program stops receiving input; its pane is \
                                     closing or its terminal has gone",
                    },
                );
            }
            return false;
        }
        if let Some(written) = notify_written {
            self.report_restart_write(seq, &written, shell_away.get());
        }
        if !shell_away.get() {
            self.last_write = Some(clock::machine_now());
        }
        true
    }

    fn report_restart_write(&self, seq: u64, written: &SyncSender<RestartWrite>, shell_away: bool) {
        if shell_away {
            if written.try_send(RestartWrite::ShellAway).is_err() {
                log::warn(
                    "daemon.pane.restart_unwritten",
                    fields! {
                        "pane" => self.pane,
                        "impact" => "the shell gave the terminal to another job before the writer \
                                     could type the resume",
                        "check" => "resume the session by hand once the shell is ready",
                    },
                );
            }
            return;
        }
        if !self.discards.is_flushed(seq)
            && let Some(io) = self.io.upgrade()
        {
            io.resume_typed();
        }
        let _ = written.try_send(RestartWrite::Written);
    }

    /// Whether the pane's shell is the foreground process group, with nothing running over it.
    /// Kitty keyboard flags in force then were left by a program that has gone, as one killed
    /// mid-turn leaves them, and a shell reads only a plain carriage return as Return.
    ///
    /// The pane's first process leading the group is not enough. A command that `exec`s a
    /// program, as a shell running one command does on its own, keeps the shell's pid for that
    /// program; and with job control off, a shell's child reads the terminal in the shell's own
    /// group. Either may have asked for those flags itself. So the group has to hold the shell
    /// alone, a shell by name.
    fn shell_in_front(&self) -> bool {
        use zeno_detect::Processes as _;
        let Some(io) = self.io.upgrade() else { return false };
        let Some(group) = io.foreground_group().filter(|&group| io.shell() == Some(group)) else {
            return false;
        };
        let Ok(group) = u32::try_from(group) else { return false };
        let Some(job) = zeno_detect::System.job(group, group) else { return false };
        matches!(job.processes.as_slice(), [only] if only.pid == group && is_shell(&only.name))
    }

    /// What `input` sends the program, and whether that is a wheel turn as arrow keys.
    fn encode(&mut self, input: Input) -> (Vec<u8>, bool) {
        match input {
            Input::Wheel(wheel) => self.wheeled(&wheel),
            other => (self.encode_unwheeled(other), false),
        }
    }

    fn encode_unwheeled(&mut self, input: Input) -> Vec<u8> {
        let shared = Arc::clone(&self.encoding);
        let mut encoding = poison::lock(&shared, "daemon.pane.encoding");
        let modes = encoding.modes;
        match input {
            Input::Reply(bytes) | Input::Bound(bytes) => bytes,
            Input::Key(key) => self.key(&mut encoding, &key),
            Input::Mouse(event) => {
                if !modes.mouse_tracking {
                    return Vec::new();
                }
                self.track_buttons(&event);
                // Shift belongs to the surface's selection, as Ghostty's default
                // `mouse-shift-capture` has it, unless the program asked for it (XTSHIFTESCAPE).
                let captured = modes.shift_capture == Some(true);
                let shifted = event.modifiers.0 & Modifiers::SHIFT.0 != 0;
                if shifted && !captured && event.action != MouseAction::Motion {
                    return Vec::new();
                }
                let event = if captured {
                    event
                } else {
                    MouseEvent {
                        modifiers: Modifiers(event.modifiers.0 & !Modifiers::SHIFT.0),
                        ..event
                    }
                };
                let geometry = encoding.geometry();
                encoding.mouse.set_geometry(geometry);
                encoding.mouse.set_button_held(self.buttons_held != 0);
                self.encoded(encoding.mouse.encode(&event))
            }
            Input::Paste { text, confirmed } => {
                if modes.bracketed_paste {
                    return encode_paste(&text, true);
                }
                if !confirmed && !paste_is_safe(&text) {
                    drop(encoding);
                    self.reports.send(self.serial, Reported::PasteHeld(text));
                    return Vec::new();
                }
                encode_paste(&text, false)
            }
            Input::BracketedPrompt(_) if !modes.bracketed_paste => Vec::new(),
            Input::BracketedPrompt(text) => self.text_and_return(&mut encoding, text, true),
            Input::CompactFocus { prefix, focus } => {
                let mut bytes = prefix.into_bytes();
                bytes.extend(self.text_and_return(&mut encoding, focus, true));
                bytes
            }
            Input::Send { text, enter, .. }
            | Input::Ring { text, enter }
            | Input::Chore { text, enter } => self.text_and_return(&mut encoding, text, enter),
            Input::RingReturn { .. } => self.enter(&mut encoding),
            Input::RestartLine { text, .. } => restart_line(text, modes.bracketed_paste),
            Input::TakeBack { chars, .. } => {
                let backspace = self.pressed(&mut encoding, &KeyEvent::press(Key::Backspace));
                backspace.repeat(chars)
            }
            Input::Press(key) if key == KeyEvent::press(Key::Enter) => self.enter(&mut encoding),
            Input::Press(key) => {
                // Somebody naming alt in a chord means the modifier, not option's compose layer.
                encoding.key.set_option_as_alt(OptionAsAlt::Always);
                let flags = modes.kitty_flags;
                if flags == 0 || !self.shell_in_front() {
                    return self.pressed(&mut encoding, &key);
                }
                encoding.key.set_kitty_flags(0);
                let bytes = self.pressed(&mut encoding, &key);
                encoding.key.set_kitty_flags(flags);
                bytes
            }
            Input::Focus(focused) => {
                if !modes.focus_events {
                    return Vec::new();
                }
                if focused { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() }
            }
            Input::Wheel(_)
            | Input::Reset
            | Input::ClearScreen { .. }
            | Input::HandoffWriter { .. } => {
                unreachable!("writer handles these inputs before encoding")
            }
        }
    }

    /// What a wheel turn sends the program, and whether that is arrow keys rather than reports of
    /// the wheel.
    fn wheeled(&mut self, wheel: &Wheel) -> (Vec<u8>, bool) {
        let shared = Arc::clone(&self.encoding);
        let mut encoding = poison::lock(&shared, "daemon.pane.encoding");
        let lines = self.scroll.lines(wheel, encoding.cell(), encoding.scroll_multiplier);
        match decide(encoding.modes, lines) {
            Wheeled::Arrows(bytes) => (bytes, true),
            Wheeled::Report(buttons) => {
                let geometry = encoding.geometry();
                encoding.mouse.set_geometry(geometry);
                let mut bytes = Vec::new();
                for button in buttons {
                    let event = MouseEvent {
                        action: MouseAction::Press,
                        button: Some(button),
                        modifiers: wheel.modifiers,
                        position: wheel.position,
                    };
                    bytes.extend(self.encoded(encoding.mouse.encode(&event)));
                }
                (bytes, false)
            }
            Wheeled::Nothing => (Vec::new(), false),
        }
    }

    fn text_and_return(&self, encoding: &mut Encoding, text: String, enter: bool) -> Vec<u8> {
        let mut bytes = sent_text(text, encoding.modes.bracketed_paste);
        if enter {
            bytes.extend(self.enter(encoding));
        }
        bytes
    }

    /// What is done to the pane itself, with whatever the program is to be sent afterwards.
    fn perform(&self, input: Input, receipt: Option<Receipt>) -> Option<Input> {
        let io = self.io.upgrade()?;
        match input {
            Input::Reset => {
                io.reset();
                if let Some(receipt) = receipt {
                    receipt.written(&self.pane);
                }
                None
            }
            Input::ClearScreen { key } => Input::after_clear(io.clear_screen(key.as_ref()), key),
            _ => None,
        }
    }

    /// A key pressed and let go, encoded against the pane's modes: the release is written only
    /// to a program that asked for releases, which the encoder decides.
    /// A sent Return: a plain carriage return to a shell in front, which reads nothing else as
    /// one whatever kitty keys a program before it left in force, and otherwise encoded as the
    /// program in front asked.
    fn enter(&self, encoding: &mut Encoding) -> Vec<u8> {
        if self.shell_in_front() {
            return b"\r".to_vec();
        }
        self.pressed(encoding, &KeyEvent::press(Key::Enter))
    }

    fn pressed(&self, encoding: &mut Encoding, key: &KeyEvent) -> Vec<u8> {
        let mut bytes = Vec::new();
        for action in [KeyAction::Press, KeyAction::Release] {
            let key = KeyEvent { action, ..key.clone() };
            bytes.extend(self.encoded(encoding.key.encode(&key)));
        }
        bytes
    }

    /// A keystroke, encoded against the pane's modes.
    fn key(&self, encoding: &mut Encoding, key: &OwnedKey) -> Vec<u8> {
        encoding.key.set_option_as_alt(key.option_as_alt);
        let raw = RawKeyEvent {
            action: key.action,
            code: key.code,
            modifiers: key.modifiers,
            consumed_modifiers: key.consumed_modifiers,
            text: &key.text,
            unshifted_codepoint: key.unshifted_codepoint,
            composing: key.composing,
        };
        self.encoded(encoding.key.encode_raw(&raw))
    }

    fn track_buttons(&mut self, event: &MouseEvent) {
        let bit = match event.button {
            Some(MouseButton::Left) => 1,
            Some(MouseButton::Right) => 2,
            Some(MouseButton::Middle) => 4,
            _ => 0,
        };
        match event.action {
            MouseAction::Press => self.buttons_held |= bit,
            MouseAction::Release => self.buttons_held &= !bit,
            MouseAction::Motion => {}
        }
    }

    fn encoded(&self, encoded: Result<Vec<u8>, EncoderError>) -> Vec<u8> {
        encoded.unwrap_or_else(|error| {
            log::warn(
                "daemon.pane.not_encoded",
                fields! {
                    "pane" => self.pane,
                    "error" => error,
                    "impact" => "that keystroke or click did not reach the pane's program",
                },
            );
            Vec::new()
        })
    }
}

/// Wheel movement Ghostty has not yet turned into whole rows or columns.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Scroll {
    pending_x: f64,
    pending_y: f64,
}

impl Scroll {
    /// Whole columns and rows a turn comes to, keeping what is left over, as Ghostty's
    /// `scrollCallback` counts them: precise deltas are pixels, and a discrete tick is at least
    /// one, times the multiplier, rows of the cell's height. `multiplier` scales both after
    /// that rounding, as Ghostty's own does, so one below 1 slows a notch rather than being
    /// rounded away.
    ///
    /// The rounding is Ghostty's on macOS, where a slow notch arrives as a tenth of one, and it
    /// is applied whatever the daemon runs on: a Linux daemon serves a Mac's window over ssh,
    /// and a Linux window reports whole notches, which it leaves alone.
    pub(crate) fn lines(
        &mut self,
        wheel: &Wheel,
        (width, height): (f64, f64),
        multiplier: f64,
    ) -> (i32, i32) {
        let y = if wheel.dy == 0.0 {
            0
        } else {
            let adjusted = if wheel.precise {
                wheel.dy * PRECISE_MULTIPLIER * multiplier
            } else {
                let tick = if wheel.dy > 0.0 { wheel.dy.max(1.0) } else { wheel.dy.min(-1.0) };
                tick * height * DISCRETE_MULTIPLIER * multiplier
            };
            accumulate(&mut self.pending_y, adjusted, height)
        };
        let x = if wheel.dx == 0.0 {
            0
        } else if wheel.precise {
            accumulate(&mut self.pending_x, wheel.dx, width)
        } else {
            whole(wheel.dx.round())
        };
        (x, y)
    }
}

fn accumulate(pending: &mut f64, delta: f64, cell: f64) -> i32 {
    let offset = *pending + delta;
    if offset.abs() < cell {
        *pending = offset;
        return 0;
    }
    let amount = offset / cell;
    *pending = offset - amount * cell;
    whole(amount.trunc())
}

/// A count of rows already rounded, which a wheel never makes large.
#[allow(clippy::cast_possible_truncation)]
fn whole(rounded: f64) -> i32 {
    rounded.clamp(-1000.0, 1000.0) as i32
}

/// What a wheel turn becomes for the program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Wheeled {
    /// Cursor keys, for a program on the alternate screen that asked for alternate scroll and
    /// no mouse reports: `less`, `man`, git's pager.
    Arrows(Vec<u8>),
    /// Wheel buttons, for a program tracking the mouse.
    Report(Vec<MouseButton>),
    /// The surface scrolls its own viewport, and the program hears nothing.
    Nothing,
}

/// Ghostty's decision, from `Surface.zig`'s `scrollCallback`.
pub(crate) fn decide(modes: InputModes, (x, y): (i32, i32)) -> Wheeled {
    if modes.alternate_screen && !modes.mouse_tracking && modes.alternate_scroll {
        let arrow: &[u8] = match (y > 0, modes.cursor_keys) {
            (true, true) => b"\x1bOA",
            (true, false) => b"\x1b[A",
            (false, true) => b"\x1bOB",
            (false, false) => b"\x1b[B",
        };
        return Wheeled::Arrows(arrow.repeat(y.unsigned_abs() as usize));
    }
    if modes.mouse_tracking {
        let vertical = if y > 0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
        let horizontal = if x > 0 { MouseButton::WheelRight } else { MouseButton::WheelLeft };
        let mut buttons = vec![vertical; y.unsigned_abs() as usize];
        buttons.extend(std::iter::repeat_n(horizontal, x.unsigned_abs() as usize));
        return Wheeled::Report(buttons);
    }
    Wheeled::Nothing
}

/// Writes all of `bytes` to the master, waiting while the program is not reading, and calls
/// `took` each time the program takes some. Stops with the rest unwritten once `abandoned`. Gives up with `BrokenPipe` once the pane lets go
/// (its wake pipe closes), so a program that never reads again cannot hold this thread.
fn write_all(
    master: &OwnedFd,
    wake: &OwnedFd,
    mut bytes: &[u8],
    write: impl Fn(&[u8]) -> io::Result<usize>,
    took: impl Fn(),
    abandoned: impl Fn() -> bool,
) -> io::Result<()> {
    while !bytes.is_empty() && !abandoned() {
        match write(bytes) {
            Ok(written) => {
                bytes = &bytes[written..];
                if written != 0 {
                    took();
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if !writable(master, wake)? {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Waits until the master takes more. False once the pane has let go.
fn writable(master: &OwnedFd, wake: &OwnedFd) -> io::Result<bool> {
    let _away = settle::away();
    loop {
        let mut watched = [
            libc::pollfd { fd: master.as_raw_fd(), events: libc::POLLOUT, revents: 0 },
            libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: `watched` is a valid array of two pollfds for the length given.
        if unsafe { libc::poll(watched.as_mut_ptr(), 2, -1) } == -1 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if watched[1].revents != 0 {
            return Ok(false);
        }
        if watched[0].revents != 0 {
            return Ok(true);
        }
    }
}

/// A descriptor for the same pipe end, close-on-exec, so the writer can watch the wake pipe
/// beside the reader.
pub(crate) fn duplicate(fd: &OwnedFd) -> io::Result<OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: F_DUPFD_CLOEXEC on a descriptor this process owns returns a new one or -1.
    let duplicate = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if duplicate == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fcntl just returned this descriptor, which nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::Moment;
    use std::io::{PipeReader, PipeWriter, Read, Write};
    use zeno_daemon_proto::input_event::{self, Input as Event};

    /// A writer for a pane with no program, writing to a pipe whose other end the test reads.
    struct Writing {
        io: Arc<PaneIo>,
        discards: Arc<Discards>,
        queue: Option<SyncSender<Stamped>>,
        written: PipeReader,
        wake: PipeWriter,
        thread: Option<std::thread::JoinHandle<()>>,
        _reports: Receiver<crate::effects::Report>,
    }

    impl Writing {
        fn new() -> Writing {
            let io = PaneIo::idle(1);
            let (written, master) = io::pipe().expect("a pipe");
            let master = OwnedFd::from(master);
            // SAFETY: fcntl on a descriptor this test owns.
            unsafe {
                let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
                assert_ne!(
                    libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK),
                    -1
                );
            }
            let (woken, wake) = io::pipe().expect("a pipe");
            let woken = OwnedFd::from(woken);
            let (queue, queued) = queue();
            let (reports, received) = Reports::with_depth(1);
            let discards = Arc::new(Discards::default());
            let writer = Writer::new(
                "p1".to_string(),
                1,
                io.encoding(),
                Arc::downgrade(&io),
                Arc::clone(&discards),
                reports,
                Unwritten::default(),
            );
            let thread = std::thread::spawn(move || writer.write(&queued, &master, &woken));
            Writing {
                io,
                discards,
                queue: Some(queue),
                written,
                wake,
                thread: Some(thread),
                _reports: received,
            }
        }

        /// Queues `input` as its pane would, saying whether the pane took it.
        fn send(&self, input: Input) -> Admitted {
            let admitted = self.discards.admit(&input);
            let stamped = match admitted {
                Admitted::Stamped(seq) => Stamped::new(seq, input, None),
                Admitted::Counted(seq) => Stamped::counted_only(seq, input),
                Admitted::Dropped | Admitted::Refused => return admitted,
            };
            let queue = self.queue.as_ref().expect("a queue");
            queue.send(stamped).expect("the writer is running");
            admitted
        }

        /// Writes `event`, and returns what reached the pipe for it once the writer has finished
        /// with it: a reply queued after it has reached the pipe too.
        fn written(&mut self, event: Event) -> Vec<u8> {
            self.send(crate::input::input_of(event).expect("something to write"));
            self.send(Input::Reply(b"<done>".to_vec()));
            let mut seen = Vec::new();
            let mut byte = [0];
            while !seen.ends_with(b"<done>") {
                self.written.read_exact(&mut byte).expect("the writer wrote");
                seen.push(byte[0]);
            }
            seen.truncate(seen.len() - b"<done>".len());
            seen
        }
    }

    impl Drop for Writing {
        fn drop(&mut self) {
            let _ = self.wake.write_all(b"x");
            self.queue = None;
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn key(text: &str) -> Event {
        Event::Key(input_event::Key { text: text.to_string(), ..Default::default() })
    }

    fn bound(bytes: &[u8]) -> Event {
        Event::Perform(input_event::Perform {
            action: Some(input_event::perform::Action::Raw(bytes.to_vec())),
            key: None,
        })
    }

    #[test]
    fn a_restart_line_is_refused_when_the_shell_does_not_hold_the_terminal() {
        let mut writing = Writing::new();
        let (written, result) = mpsc::sync_channel(1);
        writing.send(Input::RestartLine {
            text: "claude --resume s-1".to_string(),
            written: Some(written),
        });

        assert_eq!(result.recv_timeout(Duration::from_secs(2)), Ok(RestartWrite::ShellAway));
        assert_eq!(writing.io.input_at(), None);
        assert_eq!(writing.written(key("x")), b"x");
    }

    #[test]
    fn finishing_a_wake_leaves_user_input_queued_ahead_of_it_alone() {
        let mut writing = Writing::new();
        let ring_typed_at = clock::now();
        writing.send(Input::Bound(b"draft".to_vec()));
        writing.send(Input::RingReturn { ring_typed_at });
        writing.send(Input::TakeBack { chars: 5, ring_typed_at });
        assert_eq!(writing.written(key("!")), b"draft!");

        let ring_typed_at = clock::now();
        writing.send(Input::RingReturn { ring_typed_at });
        assert_eq!(writing.written(key("!")), b"\r!");
    }

    /// Input someone typed is what a program echoes, and detection takes the echo for it rather
    /// than for the agent's output; what answers the program itself is not.
    #[test]
    fn a_key_counts_as_typed_input_and_a_reply_does_not() {
        let mut writing = Writing::new();
        // Focus reports are off until a program asks for them, and one never written would
        // record nothing either way.
        poison::lock(&writing.io.encoding(), "test").modes.focus_events = true;
        writing.send(Input::Reply(b"\x1b[?1;2c".to_vec()));
        let focus = writing.written(Event::Focus(input_event::Focus { focused: true }));
        assert!(focus.ends_with(b"\x1b[I"), "the focus report was written: {focus:?}");
        assert_eq!(writing.io.input_at(), None, "a reply and a focus report are not typed");
        writing.written(key("a"));
        assert!(writing.io.input_at().is_some(), "a key is typed");
    }

    /// A Return or an Esc may answer a dialog, in either encoding a harness asks for; a key that
    /// moves around a dialog or types into it does not, and nor does Shift-Return or a release.
    #[test]
    fn a_return_or_an_esc_may_answer_a_dialog_and_other_keys_do_not() {
        for written in [&b"\r"[..], b"1\r", b"\x1b", b"\x1b[13u", b"\x1b[27u"] {
            assert!(answers(written), "{written:?}");
        }
        for written in [&b"\x1b[B"[..], b"\t", b"x", b"1", b"\x1b[27;2;13~", b"\x1b[13;1:3u"] {
            assert!(!answers(written), "{written:?}");
        }
    }

    /// A paste bigger than the program reads at once is written in pieces as it reads them, and
    /// it echoes each piece as it goes: the paste is typed from its first byte, not its last.
    #[test]
    fn a_paste_counts_as_typed_while_it_is_still_being_written() {
        let writing = Writing::new();
        let text = "a".repeat(1024 * 1024);
        writing.send(
            crate::input::input_of(Event::Paste(input_event::Paste { text, confirmed: true }))
                .expect("a paste"),
        );
        // Nothing has read any of it yet.
        until_input(&writing, None);
    }

    /// A paste written over seconds is echoed as each piece is taken, and the echo of every
    /// piece is typing, not only the first and the last.
    #[test]
    fn a_paste_counts_as_typed_each_time_the_program_takes_more_of_it() {
        let mut writing = Writing::new();
        writing.send(
            crate::input::input_of(Event::Paste(input_event::Paste {
                text: "a".repeat(1024 * 1024),
                confirmed: true,
            }))
            .expect("a paste"),
        );
        let started = until_input(&writing, None);
        // For the writer to fill the pipe and stop, so that what it writes next is what the read
        // below makes room for. Nothing says when it has.
        std::thread::sleep(Duration::from_millis(50));
        let mut taken = vec![0; 256 * 1024];
        writing.written.read_exact(&mut taken).expect("the writer wrote");
        until_input(&writing, Some(started));
    }

    /// Waits for the pane's input time to be set, and later than `after`.
    fn until_input(writing: &Writing, after: Option<Moment>) -> Moment {
        let deadline = Instant::now() + zeno_harness::PATIENCE;
        loop {
            if let Some(at) =
                writing.io.input_at().filter(|&at| after.is_none_or(|after| at > after))
            {
                return at;
            }
            assert!(Instant::now() < deadline, "no input time after {after:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A binding's bytes, such as shift+enter's `text:\n` or option+left's word jump, are
    /// typed as surely as the key they replace.
    #[test]
    fn a_bindings_bytes_count_as_typed_input() {
        let mut writing = Writing::new();
        writing.written(bound(b"\x1bb"));
        assert!(writing.io.input_at().is_some());
    }

    fn wheel(dy: f64, precise: bool) -> Wheel {
        Wheel { dx: 0.0, dy, precise, modifiers: Modifiers::NONE, position: (0.0, 0.0) }
    }

    /// A program that stops reading leaves pointer input queued behind what it has not taken.
    /// Once it is called stuck that input is stale, and so is what arrives until it reads again:
    /// neither reaches it, and a key queued among them still does.
    #[test]
    fn pointer_input_for_a_program_that_stopped_reading_is_dropped_and_keys_are_not() {
        let mut writing = Writing::new();
        // A wheel turn a pager is sent as arrows, which need no mouse encoder to write.
        {
            let encoding = writing.io.encoding();
            let mut encoding = poison::lock(&encoding, "test");
            encoding.modes.alternate_screen = true;
            encoding.modes.alternate_scroll = true;
        }
        let blocking = "a".repeat(1024 * 1024);
        writing.send(Input::Paste { text: blocking.clone(), confirmed: true });
        assert!(matches!(writing.send(Input::Wheel(wheel(1.0, false))), Admitted::Stamped(_)));
        writing.send(crate::input::input_of(key("k")).expect("a key"));
        writing.discards.went_stuck();
        assert_eq!(writing.send(Input::Wheel(wheel(1.0, false))), Admitted::Dropped);

        let written = writing.written(key("z"));
        assert!(written.starts_with(blocking.as_bytes()), "the paste went first");
        assert_eq!(&written[blocking.len()..], b"kz", "the key went, and no arrow");
        assert_eq!(writing.discards.reading_again(), 1, "one turn was dropped as it arrived");
        assert!(matches!(writing.send(Input::Wheel(wheel(1.0, false))), Admitted::Stamped(_)));
    }

    fn mouse(action: zeno_daemon_proto::MouseAction, x: f64) -> Event {
        Event::Mouse(input_event::Mouse {
            action: action.into(),
            button: zeno_daemon_proto::MouseButton::Left.into(),
            mods: 0,
            x,
            y: 25.0,
        })
    }

    /// A button released while the program has stopped reading is dropped, and still counted.
    /// Left held, a drag carried past the pane's edge once the program reads again would be
    /// reported to it, which only a held button's drag is.
    #[test]
    fn a_release_dropped_for_a_program_that_stopped_reading_still_lets_go_of_the_button() {
        use zeno_daemon_proto::MouseAction::{Motion, Press, Release};
        let (inside, outside) = (15.0, 900.0);
        let mut writing = Writing::new();
        {
            let mut terminal = Terminal::new(80, 24).expect("a terminal");
            terminal.resize(80, 24, (10, 20)).expect("a size");
            terminal.write(b"\x1b[?1002h\x1b[?1006h");
            let encoding = writing.io.encoding();
            let mut encoding = poison::lock(&encoding, "test");
            encoding.refresh(&terminal);
            encoding.resize(Grid { cols: 80, rows: 24, width_px: 800, height_px: 480 });
        }
        assert!(!writing.written(mouse(Press, inside)).is_empty(), "the press was reported");
        assert!(!writing.written(mouse(Motion, outside)).is_empty(), "a held drag is reported");

        writing.discards.went_stuck();
        let release = crate::input::input_of(mouse(Release, inside)).expect("a release");
        let admitted = writing.send(release);
        assert!(matches!(admitted, Admitted::Counted(_)), "{admitted:?}");
        assert_eq!(writing.discards.reading_again(), 1);

        let dragged = writing.written(mouse(Motion, outside));
        assert!(dragged.is_empty(), "the button was left held: {dragged:?}");
    }

    /// What a clear sends the program after it. On the alternate screen that is the key that
    /// asked, which is typed: its echo is somebody's keystroke, not the program at work. The
    /// form feed a shell is sent to draw its prompt again answers the clear, not a person.
    #[test]
    fn the_key_a_clear_hands_a_program_counts_as_typed_and_the_form_feed_does_not() {
        let key = OwnedKey {
            action: KeyAction::Press,
            code: 30,
            modifiers: 8,
            consumed_modifiers: 0,
            text: "k".to_string(),
            unshifted_codepoint: u32::from('k'),
            composing: false,
            option_as_alt: OptionAsAlt::Never,
        };
        let sent = Input::after_clear(Cleared::Alternate, Some(key.clone()));
        assert!(matches!(&sent, Some(Input::Key(sent)) if *sent == key), "{sent:?}");
        assert!(sent.is_some_and(|sent| sent.is_typed()));

        let redraw = Input::after_clear(Cleared::AtPrompt, Some(key.clone())).unwrap();
        assert!(matches!(&redraw, Input::Reply(bytes) if bytes == &[0x0c]), "{redraw:?}");
        assert!(!redraw.is_typed());
        assert!(Input::after_clear(Cleared::Elsewhere, Some(key)).is_none());
    }

    #[test]
    fn a_discrete_tick_is_three_rows_and_a_precise_turn_waits_for_a_whole_row() {
        let mut scroll = Scroll::default();
        assert_eq!(scroll.lines(&wheel(1.0, false), (10.0, 20.0), 1.0), (0, 3));
        assert_eq!(scroll.lines(&wheel(-1.0, false), (10.0, 20.0), 1.0), (0, -3));
        assert_eq!(scroll.lines(&wheel(15.0, true), (10.0, 20.0), 1.0), (0, 0), "under a row");
        assert_eq!(scroll.lines(&wheel(15.0, true), (10.0, 20.0), 1.0), (0, 1), "thirty pixels");
    }

    /// A slow notch arrives on a Mac as a tenth of one, and counts as a whole one, which the
    /// multiplier then scales: at a half, a notch is a row and a half, so a row, where scaling
    /// first would round it back up to a whole notch and send three.
    #[test]
    fn the_multiplier_scales_a_notch_after_it_is_rounded_up() {
        let mut scroll = Scroll::default();
        assert_eq!(scroll.lines(&wheel(0.1, false), (10.0, 20.0), 1.0), (0, 3), "a slow notch");
        assert_eq!(scroll.lines(&wheel(1.0, false), (10.0, 20.0), 0.5), (0, 1));
        assert_eq!(scroll.lines(&wheel(0.1, false), (10.0, 20.0), 0.5), (0, 1));
        assert_eq!(scroll.lines(&wheel(30.0, true), (10.0, 20.0), 2.0), (0, 3), "sixty pixels");
    }

    #[test]
    fn a_pager_on_the_alternate_screen_gets_arrows_in_its_cursor_key_mode() {
        let pager =
            InputModes { alternate_screen: true, alternate_scroll: true, ..InputModes::default() };
        assert_eq!(decide(pager, (0, 2)), Wheeled::Arrows(b"\x1b[A\x1b[A".to_vec()));
        let application = InputModes { cursor_keys: true, ..pager };
        assert_eq!(decide(application, (0, -1)), Wheeled::Arrows(b"\x1bOB".to_vec()));
    }

    #[test]
    fn a_program_tracking_the_mouse_gets_wheel_buttons_and_otherwise_nothing() {
        let tracking = InputModes {
            mouse_tracking: true,
            alternate_screen: true,
            alternate_scroll: true,
            ..InputModes::default()
        };
        assert_eq!(
            decide(tracking, (1, -2)),
            Wheeled::Report(vec![
                MouseButton::WheelDown,
                MouseButton::WheelDown,
                MouseButton::WheelRight
            ])
        );
        assert_eq!(decide(InputModes::default(), (0, 3)), Wheeled::Nothing);
        let no_alternate_scroll = InputModes { alternate_screen: true, ..InputModes::default() };
        assert_eq!(decide(no_alternate_scroll, (0, 3)), Wheeled::Nothing);
    }

    fn send(text: &str, keys: &[&str], enter: bool) -> Event {
        Event::Send(input_event::Send {
            text: text.to_string(),
            enter,
            keys: keys.iter().map(ToString::to_string).collect(),
        })
    }

    /// What a send is written as, in order: its text, each key alone and spaced, its Return
    /// alone and spaced too once keys came before it.
    #[test]
    fn a_send_with_keys_is_its_text_then_each_key_then_its_return_each_spaced() {
        let input = crate::input::input_of(send("hi", &["down", "2"], true)).expect("a send");
        let writes: Vec<String> =
            input.writes().iter().map(|(input, paced)| format!("{input:?} {paced}")).collect();
        assert_eq!(writes.len(), 4, "{writes:#?}");
        assert!(
            writes[0].starts_with("Send { text: \"hi\", keys: [], enter: false")
                && writes[0].ends_with("false")
        );
        assert!(writes[1].contains("ArrowDown") && writes[1].ends_with("true"));
        assert!(writes[2].contains("Digit2") && writes[2].ends_with("true"));
        assert!(writes[3].contains("Enter") && writes[3].ends_with("true"));
        let plain = crate::input::input_of(send("hi", &[], true)).expect("a send");
        assert_eq!(plain.writes().len(), 1, "with no keys, text and Return are one write");
    }

    #[test]
    fn a_send_naming_a_key_nobody_knows_writes_nothing() {
        assert!(crate::input::input_of(send("hi", &["down", "hyper+q"], true)).is_none());
    }

    #[test]
    fn a_paced_key_waits_out_the_gap_since_the_last_write_and_no_longer() {
        let now = Instant::now();
        assert_eq!(pause_before(None, now), Duration::ZERO);
        assert_eq!(pause_before(Some(now), now), SEND_KEY_GAP);
        assert_eq!(pause_before(Some(now), now + SEND_KEY_GAP / 2), SEND_KEY_GAP / 2);
        assert_eq!(pause_before(Some(now), now + SEND_KEY_GAP * 2), Duration::ZERO);
    }

    /// A reply to a terminal query is written while a send's keys wait out their gaps, rather
    /// than after the last of them; what somebody types meanwhile waits for the send, in order.
    #[test]
    fn a_reply_skips_a_sends_pacing_and_a_typed_key_does_not() {
        let mut writing = Writing::new();
        writing.send(crate::input::input_of(send("", &["a", "b", "c", "d"], false)).unwrap());
        writing.send(crate::input::input_of(key("z")).unwrap());
        writing.send(Input::Reply(b"<r>".to_vec()));
        let mut seen = Vec::new();
        let mut byte = [0];
        while !seen.ends_with(b"z") {
            writing.written.read_exact(&mut byte).expect("the writer wrote");
            seen.push(byte[0]);
        }
        assert_eq!(seen, b"a<r>bcdz", "{:?}", String::from_utf8_lossy(&seen));
    }

    #[test]
    fn a_wake_return_queued_behind_a_paced_send_is_skipped_after_its_keys() {
        let mut writing = Writing::new();
        let ring_typed_at = clock::now();
        writing.send(crate::input::input_of(send("", &["a", "b", "c", "d"], false)).unwrap());
        writing.send(Input::RingReturn { ring_typed_at });
        writing.send(crate::input::input_of(key("z")).unwrap());

        let mut seen = Vec::new();
        let mut byte = [0];
        while !seen.ends_with(b"z") {
            writing.written.read_exact(&mut byte).expect("the writer wrote");
            seen.push(byte[0]);
        }
        assert_eq!(seen, b"abcdz", "{:?}", String::from_utf8_lossy(&seen));
    }

    /// Replies arriving one after another, as from a program that asks its next query once it
    /// has its last answer, do not hold a send's next key back: each key waits its gap from the
    /// last write before its wait began, and no longer.
    #[test]
    fn a_stream_of_replies_does_not_hold_back_a_sends_next_key() {
        const REPLIES: usize = 200;
        let mut writing = Writing::new();
        writing.send(crate::input::input_of(send("", &["a", "b"], false)).unwrap());
        let mut seen = Vec::new();
        let mut byte = [0];
        let mut sent = 0;
        while !seen.contains(&b'b') {
            writing.written.read_exact(&mut byte).expect("the writer wrote");
            seen.push(byte[0]);
            // Each answer, or the first key, is followed a little later by the next query's.
            if matches!(byte[0], b'a' | b'.') && sent < REPLIES {
                std::thread::sleep(Duration::from_millis(1));
                writing.send(Input::Reply(b".".to_vec()));
                sent += 1;
            }
        }
        let replies = seen.len() - 2;
        assert!(
            replies < REPLIES,
            "b waited for the replies to stop: {:?}",
            String::from_utf8_lossy(&seen)
        );
    }

    /// A key a send presses is typed by someone, as a keystroke is, so the doorbell knows a
    /// prompt was touched.
    #[test]
    fn a_key_a_send_presses_counts_as_typed() {
        let mut writing = Writing::new();
        let written = writing.written(send("", &["down"], false));
        assert_eq!(written, b"\x1b[B");
        assert!(writing.io.input_at().is_some());
    }
}
