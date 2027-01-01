//! A pane's headless terminal: every byte its program writes, parsed by the same libghostty-vt
//! a surface runs.
//!
//! This is what queries are answered from, what `pane read` and a replay read, and what a
//! surface is brought back to after it attaches or falls behind. It lives under the pane's own
//! lock, which the pane's reader holds per chunk and nothing holds while waiting on anything
//! else.

use std::cell::Cell;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use zeno_core::daemon_settings::DEFAULT_SCROLLBACK_BYTES;
use zeno_core::diagnostics::poison;
use zeno_daemon_proto as proto;
use zeno_vt::{
    Answers, ColorScheme, CompressionStep, Format, Palette, Rgb, Rows, ScreenExtras,
    ScreenFormatOptions, Terminal, TerminalError, TerminalOptions,
};

use crate::clock;
use crate::command_status::{Command, CommandSettings};
use crate::effects::Happened;
use crate::program_status::Statuses;
use crate::pty::Grid;
use crate::spawn;
use crate::stream::{Bridge, Refusal, Written};

/// Bytes of kitty graphics kept per screen: Ghostty's own `image-storage-limit`.
///
/// The daemon answers a program's image commands and the surface's answers are discarded, so
/// the daemon's store has to say what the surface's would. libghostty evicts the oldest image
/// to make room and fails only when one image is larger than the whole store, so any smaller
/// store refuses an image the surface would take, or forgets an id the surface still holds.
/// The bytes are spent only by panes whose programs send images, which the surface holds too.
///
/// What that costs: the limit is per screen, so a pane holds 640 MB at worst on its primary and
/// alternate screens, and the surface holds the same images again. A replay carries no images,
/// so whenever one is sent this store is emptied too ([`Screen::attach`]): it never answers for
/// an id the surface no longer has. If the app ever exposes Ghostty's `image-storage-limit`, this
/// takes the same value.
const KITTY_IMAGE_BYTES: u64 = 320_000_000;

/// How long a kitty image still arriving may go without a chunk before the daemon takes its
/// program to be gone.
const LOADING_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Everything the app has said that each pane's terminal applies: what it draws with and
/// allows, and how much history to keep.
///
/// Numbered, because it reaches panes after the session's lock is let go, and two changes in
/// quick succession can reach a pane in either order: a pane applies a generation only if it is
/// newer than the one it has.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Settled {
    pub(crate) generation: u64,
    pub(crate) appearance: Appearance,
    pub(crate) scrollback: usize,
    /// How far a wheel turn scrolls the program, as a multiple of Ghostty's own distances.
    pub(crate) scroll_multiplier: f64,
    /// What a shell's command is shown for, and how long it runs before its end reads done or
    /// error.
    pub(crate) commands: CommandSettings,
}

/// The history `settings` say each pane keeps, in bytes.
pub(crate) fn scrollback_bytes(settings: &proto::Settings) -> usize {
    let bytes = settings.scrollback_bytes.unwrap_or(DEFAULT_SCROLLBACK_BYTES);
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// What the app draws with and allows, as the terminal is told it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Appearance {
    palette: Palette,
    foreground: Option<Rgb>,
    background: Option<Rgb>,
    cursor: Option<Rgb>,
    pub(crate) scheme: Option<ColorScheme>,
    clipboard_write: bool,
}

impl Appearance {
    pub(crate) fn of(settings: &proto::Settings) -> Appearance {
        let mut palette = *builtin_palette();
        let mut appearance = Appearance {
            palette,
            foreground: None,
            background: None,
            cursor: None,
            scheme: None,
            clipboard_write: settings.clipboard_write.unwrap_or(true),
        };
        if let Some(sent) = &settings.palette {
            for (entry, &color) in palette.iter_mut().zip(&sent.entries) {
                *entry = rgb(color);
            }
            appearance.palette = palette;
            appearance.foreground = Some(rgb(sent.foreground));
            appearance.background = Some(rgb(sent.background));
            appearance.cursor = sent.cursor.map(rgb);
            appearance.scheme = match sent.scheme() {
                proto::ColorScheme::Dark => Some(ColorScheme::Dark),
                proto::ColorScheme::Light => Some(ColorScheme::Light),
                proto::ColorScheme::Unspecified => None,
            };
        }
        appearance
    }

    /// The background of a selected row: the theme's own, with some of the color of its text.
    /// Every color a row's text has stays about as easy to read on it, which holds for no entry of
    /// the palette in every theme, light and dark.
    fn highlight(&self) -> Option<Rgb> {
        const TEXT_PERCENT: u16 = 16;
        let mix = |back: u8, text: u8| {
            let mixed = u16::from(back) * (100 - TEXT_PERCENT) + u16::from(text) * TEXT_PERCENT;
            u8::try_from((mixed + 50) / 100).expect("between the two colors")
        };
        let (back, text) = (self.background?, self.foreground?);
        Some(Rgb { r: mix(back.r, text.r), g: mix(back.g, text.g), b: mix(back.b, text.b) })
    }

    fn answers(&self) -> Answers {
        let mut answers = Answers {
            color_scheme: self.scheme,
            // As Ghostty answers XTVERSION, and from the version TERM_PROGRAM_VERSION gives.
            version: format!("ghostty {}", spawn::GHOSTTY_VERSION),
            ..Answers::default()
        };
        // Clipboard access (52) is claimed only while writes are allowed, as Ghostty claims it.
        if !self.clipboard_write {
            answers.primary_attributes.1.retain(|&feature| feature != 52);
        }
        answers
    }
}

/// libghostty's own palette, for the entries an app's palette leaves out.
fn builtin_palette() -> &'static Palette {
    static PALETTE: OnceLock<Palette> = OnceLock::new();
    PALETTE.get_or_init(|| {
        Terminal::new(1, 1).map_or([Rgb::default(); 256], |terminal| terminal.default_palette())
    })
}

fn rgb(color: u32) -> Rgb {
    let [_, r, g, b] = color.to_be_bytes();
    Rgb { r, g, b }
}

/// What a program is told when the app's appearance changes, if it asked (mode 2031).
pub(crate) fn scheme_report(scheme: ColorScheme) -> &'static [u8] {
    match scheme {
        ColorScheme::Dark => b"\x1b[?997;1n",
        ColorScheme::Light => b"\x1b[?997;2n",
    }
}

/// What a clear_screen did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cleared {
    /// Everything went, at a shell's prompt, and the shell is to redraw it.
    AtPrompt,
    /// History and the rows above the cursor went.
    Elsewhere,
    /// Nothing: the alternate screen is the program's, and the key is too.
    Alternate,
    /// Nothing yet: the pane is held for a handoff, and it is done if the handoff fails.
    Deferred,
}

pub(crate) struct Screen {
    terminal: Terminal,
    turn: Option<TurnMark>,
    pub(crate) program_status: Statuses,
    /// Where the terminal's effect handler leaves what a write produced, for whoever wrote to
    /// take once the write returns. Only ever locked by a holder of the pane's lock.
    happened: Arc<Mutex<Vec<Happened>>>,
    /// Every byte the terminal has been fed, which is where a stream attached now picks up.
    offset: u64,
    /// Moves whenever the screen may have: every write, and every resize, which rewraps it.
    content_seq: u64,
    /// How many times a program has set the title, counting a repeat of the same title.
    title_writes: u64,
    /// [`Screen::title_writes`] when a new agent took the pane, so the title it found there is
    /// the last agent's: agent detection reads none until a program writes another.
    title_inherited_at: Option<u64>,
    /// The last OSC 9 payload, which the pane's reader parses and sets with the output it came
    /// in, so the screen and the payload a capture reads together are of one moment.
    progress: String,
    /// The settings last applied, by generation, with the two a newer one is compared with.
    generation: u64,
    scheme: Option<ColorScheme>,
    highlight: Option<Rgb>,
    scrollback: usize,
    scroll_multiplier: f64,
    /// The bridge drawing this pane, if one is attached.
    bridge: Option<Bridge>,
    /// The size a kitty image still arriving had reached, and when it last grew.
    arriving: Option<(u64, Instant)>,
    /// Rows trimmed off the top of the primary screen's history before this terminal held it:
    /// by the daemons this pane was handed over from, whose replay began at their oldest row.
    trimmed_before: u64,
    /// The blank rows this terminal started with, which the reset beginning a handoff's replay
    /// counted as trimmed from its primary screen. They were never the pane's rows.
    rows_discarded_by_replay: u64,
    /// The primary screen's oldest row as of the last output taken while it showed: what a
    /// handoff on the alternate screen numbers the primary screen's rows from, since the
    /// primary screen's count cannot be read while the alternate one shows.
    primary_oldest_row: u64,
    /// How many reads have reached the primary screen's history. A read restores the compressed
    /// pages it touches, and libghostty's own activity token does not say so.
    history_reads: Cell<u64>,
}

/// What a pane's scrollback compression starts over on: any change means there may be raw
/// history to compress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CompressionActivity {
    terminal: u64,
    history_reads: u64,
}

struct TurnMark {
    top: u64,
    rows: Vec<String>,
    above: Vec<String>,
    cols: u16,
    screen: zeno_vt::Screen,
}

/// How many history rows above the screen a turn's mark keeps to detect an erase.
const MARKED_ABOVE: u64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TurnStart {
    pub(crate) row: u64,
    /// Rows may have moved under the turn. Pruning the oldest rows preserves their numbering.
    pub(crate) moved: bool,
}

impl std::fmt::Debug for Screen {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Screen")
            .field("offset", &self.offset)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl Screen {
    pub(crate) fn new(grid: Grid, settled: &Settled) -> Result<Screen, TerminalError> {
        let mut terminal = Terminal::with_options(TerminalOptions {
            cell_pixels: cell_pixels(grid),
            scrollback_bytes: Some(settled.scrollback),
            kitty_image_bytes: Some(KITTY_IMAGE_BYTES),
            answers: settled.appearance.answers(),
            terminfo_name: Some(spawn::TERM.to_string()),
            ..TerminalOptions::new(grid.cols, grid.rows)
        })?;
        let happened = Arc::new(Mutex::new(Vec::new()));
        let heard = Arc::clone(&happened);
        terminal.set_effect_handler(move |effect| {
            poison::lock(&heard, "daemon.pane.effects").push(Happened::from_effect(&effect));
        });
        let mut program_status = Statuses::default();
        program_status.set_command_settings(&settled.commands);
        let mut screen = Screen {
            terminal,
            turn: None,
            program_status,
            happened,
            offset: 0,
            content_seq: 0,
            title_writes: 0,
            title_inherited_at: None,
            progress: String::new(),
            generation: settled.generation,
            scheme: settled.appearance.scheme,
            highlight: None,
            scrollback: settled.scrollback,
            scroll_multiplier: settled.scroll_multiplier,
            bridge: None,
            arriving: None,
            trimmed_before: 0,
            rows_discarded_by_replay: 0,
            primary_oldest_row: 0,
            history_reads: Cell::new(0),
        };
        screen.appear(&settled.appearance);
        Ok(screen)
    }

    /// Output for the pane: to the attached bridge first, so a surface never waits on the
    /// parse, then to the terminal. Returns what it asked for.
    pub(crate) fn output(&mut self, bytes: &[u8]) -> Vec<Happened> {
        if let Some(bridge) = &mut self.bridge {
            bridge.offer(bytes);
        }
        self.feed(bytes)
    }

    fn feed(&mut self, bytes: &[u8]) -> Vec<Happened> {
        self.terminal.write(bytes);
        self.offset += bytes.len() as u64;
        // Rows a program trims in the same output that enters the alternate screen are missed.
        if matches!(self.terminal.active_screen(), zeno_vt::Screen::Primary) {
            self.primary_oldest_row = self.oldest_row();
        }
        let arrived = self.terminal.kitty_image_loading_bytes();
        if self.arriving.is_none_or(|(bytes, _)| bytes != arrived) {
            self.arriving = (arrived > 0).then(|| (arrived, clock::machine_now()));
        }
        if !bytes.is_empty() {
            self.content_seq += 1;
        }
        let happened = std::mem::take(&mut *poison::lock(&self.happened, "daemon.pane.effects"));
        let happened: Vec<Happened> = happened
            .into_iter()
            .filter_map(|happened| match happened {
                Happened::ProgramStatus(update) => {
                    self.program_status.update(update);
                    None
                }
                Happened::Title(_) => {
                    self.title_writes += 1;
                    Some(happened)
                }
                _ => Some(happened),
            })
            .collect();
        // Read once the write is parsed, so a command that switched screens within it is caught;
        // one that switched there and back within a single read is too quick to matter.
        if self.program_status.command_watches_screen()
            && self.terminal.active_screen() == zeno_vt::Screen::Alternate
        {
            self.program_status.command(Command::hide);
        }
        happened
    }

    pub(crate) fn content_seq(&self) -> u64 {
        self.content_seq
    }

    pub(crate) fn title_writes(&self) -> u64 {
        self.title_writes
    }

    /// The title stands as the last agent's until a program writes another.
    pub(crate) fn inherit_title(&mut self) {
        self.title_inherited_at = Some(self.title_writes);
    }

    /// The title agent detection reads: none while it is the last agent's.
    pub(crate) fn detected_title(&self) -> String {
        if self.title_inherited_at == Some(self.title_writes) {
            return String::new();
        }
        self.terminal.title()
    }

    pub(crate) fn set_progress(&mut self, payload: &str) {
        self.progress.clear();
        self.progress.push_str(payload);
    }

    /// The last OSC 9 payload the pane's program wrote, or empty.
    pub(crate) fn progress(&self) -> &str {
        &self.progress
    }

    /// How far a wheel turn scrolls the program, as the settings last applied say.
    pub(crate) fn scroll_multiplier(&self) -> f64 {
        self.scroll_multiplier
    }

    /// Applies settings newer than the ones the terminal has, and says what changed: whether
    /// the scheme turned for a program that asked to hear of it (mode 2031), and a scrollback
    /// the terminal would not take. Older settings are ignored.
    pub(crate) fn settle(&mut self, settled: &Settled) -> Option<Settling> {
        if settled.generation <= self.generation {
            return None;
        }
        self.generation = settled.generation;
        self.scroll_multiplier = settled.scroll_multiplier;
        self.program_status.set_command_settings(&settled.commands);
        self.appear(&settled.appearance);
        let turned = settled.appearance.scheme.filter(|&scheme| self.scheme != Some(scheme));
        self.scheme = settled.appearance.scheme;
        let mut settling = Settling {
            report: turned
                .filter(|_| self.terminal.mode(zeno_vt::Mode::COLOR_SCHEME_REPORT))
                .map(scheme_report),
            scrollback: Ok(()),
        };
        if settled.scrollback != self.scrollback {
            settling.scrollback = self.terminal.set_scrollback_bytes(settled.scrollback);
            if settling.scrollback.is_ok() {
                self.scrollback = settled.scrollback;
            }
        }
        Some(settling)
    }

    /// The background of a selected row, when an app has said which theme it has.
    pub(crate) fn highlight(&self) -> Option<Rgb> {
        self.highlight
    }

    fn appear(&mut self, appearance: &Appearance) {
        self.highlight = appearance.highlight();
        self.terminal.set_default_palette(&appearance.palette);
        self.terminal.set_default_colors(
            appearance.foreground,
            appearance.background,
            appearance.cursor,
        );
        self.terminal.set_answers(appearance.answers());
    }

    /// Attaches a bridge where the stream stands: told the offset, then a replay composed now,
    /// so no byte is lost or doubled between the replay and the output after it. A bridge
    /// already attached stays unless `takeover`, and is told why it goes.
    pub(crate) fn attach(&mut self, bridge: Bridge, takeover: bool) -> Result<(), Refusal> {
        if self.bridge.is_some() && !takeover {
            return Err(bridge.refused(
                proto::AttachRefusal::AttachedElsewhere,
                "another bridge is drawing this pane; attach with takeover to replace it"
                    .to_string(),
            ));
        }
        if let Some(displaced) = self.bridge.take() {
            displaced.detach(proto::DetachReason::TakenOver);
        }
        bridge.attached(self.offset);
        bridge.replay(&self.replay());
        self.forget_kitty_images(clock::machine_now());
        self.bridge = Some(bridge);
        Ok(())
    }

    /// Ghostty's clear_screen ([`Terminal::clear_screen`]), and the surface drawing the pane
    /// sent the result, since nothing in the output stream says what happened. True at a prompt,
    /// where the shell is to be asked to draw its prompt again.
    pub(crate) fn clear_screen(&mut self) -> Cleared {
        if self.terminal.active_screen() == zeno_vt::Screen::Alternate {
            return Cleared::Alternate;
        }
        self.content_seq += 1;
        let at_prompt = self.terminal.clear_screen();
        if let Some(bridge) = &self.bridge {
            bridge.replay(&self.replay());
            self.forget_kitty_images(clock::machine_now());
        }
        if at_prompt { Cleared::AtPrompt } else { Cleared::Elsewhere }
    }

    /// Lets go of bridge `id`, if it is still the one attached.
    pub(crate) fn detach(&mut self, id: u64) {
        if self.bridge.as_ref().is_some_and(|bridge| bridge.id() == id) {
            self.bridge = None;
        }
    }

    /// Tells the attached bridge why the pane is going, and says when that has been written.
    pub(crate) fn close(&mut self, reason: proto::DetachReason) -> Option<Written> {
        self.bridge.take().map(|bridge| bridge.detach(reason))
    }

    /// Whether the attached bridge's window is full: output waits for its credit.
    pub(crate) fn bridge_is_full(&self) -> bool {
        self.bridge.as_ref().is_some_and(Bridge::is_full)
    }

    /// Takes a bridge's acknowledgement, and catches it up with the screen once a bridge that
    /// fell behind has half its window free again.
    pub(crate) fn acknowledge(&mut self, id: u64, bytes: u64) {
        let Some(bridge) = self.bridge.as_mut().filter(|bridge| bridge.id() == id) else { return };
        if bridge.acknowledge(bytes) {
            bridge.replay(&self.terminal.catch_up());
            self.forget_kitty_images(clock::machine_now());
        }
    }

    /// Forgets the kitty images, since the surface a replay was just sent to holds none.
    ///
    /// An image still arriving is spared, since forgetting it would fail the chunks to come,
    /// unless it has not grown for [`LOADING_GRACE`]: its program was cut off mid-upload, and
    /// libghostty would keep it arriving, and the images known, until the pane is reset.
    fn forget_kitty_images(&mut self, now: Instant) {
        if self.arriving.is_some_and(|(_, grew)| now.duration_since(grew) >= LOADING_GRACE) {
            self.terminal.drop_kitty_image_loading();
            self.arriving = None;
        }
        self.terminal.forget_kitty_images();
    }

    pub(crate) fn resize(&mut self, grid: Grid) -> Result<(), TerminalError> {
        self.content_seq += 1;
        self.terminal.resize(grid.cols, grid.rows, cell_pixels(grid))
    }

    /// Rebuilds the pane from `replay`, composed by the daemon handing it over, and numbers the
    /// replay's oldest row as `oldest_row`, the number that daemon gave it, so that rows keep
    /// their numbers. The replay begins with a full reset, which counts every row this new
    /// terminal holds as trimmed: those are measured first, since once the replay leaves the
    /// alternate screen showing, the primary screen's count cannot be read.
    pub(crate) fn take_over(&mut self, replay: &[u8], oldest_row: u64) {
        self.trimmed_before = oldest_row;
        self.rows_discarded_by_replay = self.terminal.total_rows() as u64;
        self.primary_oldest_row = oldest_row;
        drop(self.output(replay));
    }

    /// What a daemon taking the pane over numbers the replay's first row of the primary screen
    /// as: its oldest row now, or as it was when the alternate screen was entered.
    pub(crate) fn handed_over_oldest_row(&self) -> u64 {
        match self.terminal.active_screen() {
            zeno_vt::Screen::Primary => self.oldest_row(),
            zeno_vt::Screen::Alternate => self.primary_oldest_row,
        }
    }

    /// The number of the oldest row still held. Rows are numbered from the start of the pane's
    /// history, so a row keeps its number as rows above it are trimmed, until a rewrap. The
    /// alternate screen keeps no history, and numbers its rows on its own.
    pub(crate) fn oldest_row(&self) -> u64 {
        match self.terminal.active_screen() {
            zeno_vt::Screen::Primary => {
                self.trimmed_before
                    + self.terminal.rows_trimmed().saturating_sub(self.rows_discarded_by_replay)
            }
            zeno_vt::Screen::Alternate => self.terminal.rows_trimmed(),
        }
    }

    pub(crate) fn mark_turn(&mut self) {
        let oldest = self.oldest_row();
        let top = oldest + self.terminal.scrollback_rows() as u64;
        let rows = self.rows(top, u32::MAX).lines;
        let first_above = top.saturating_sub(MARKED_ABOVE).max(oldest);
        let above = self.rows(first_above, u32::try_from(top - first_above).unwrap_or(0)).lines;
        self.terminal.track_active_row(0);
        self.turn = Some(TurnMark {
            top,
            rows,
            above,
            cols: self.terminal.columns(),
            screen: self.terminal.active_screen(),
        });
    }

    /// Starts at the first marked row the agent changed, including prompts redrawn in place.
    pub(crate) fn turn_start(&self) -> Option<TurnStart> {
        let mark = self.turn.as_ref()?;
        let oldest = self.oldest_row();
        if self.terminal.active_screen() != mark.screen {
            return Some(TurnStart { row: oldest, moved: true });
        }
        let top =
            self.terminal.tracked_screen_row().map_or(mark.top, |row| oldest + u64::from(row));
        let first_above = top.saturating_sub(mark.above.len() as u64);
        let above = self.rows(first_above, u32::try_from(mark.above.len()).unwrap_or(u32::MAX));
        let now = self.rows(top, u32::try_from(mark.rows.len()).unwrap_or(u32::MAX));
        let still_held = usize::try_from(above.from - first_above).unwrap_or(usize::MAX);
        let moved = top != mark.top
            || self.terminal.columns() != mark.cols
            || mark.above.get(still_held..).is_some_and(|then| then != above.lines);
        if top >= now.end {
            return Some(TurnStart { row: now.oldest, moved: true });
        }
        let trimmed = usize::try_from(now.from - top).unwrap_or(usize::MAX);
        let then = mark.rows.get(trimmed..).unwrap_or_default();
        let same = then.iter().zip(&now.lines).take_while(|(then, now)| then == now).count();
        if trimmed > 0 && same == 0 {
            // The turn may have begun in the rows discarded from history.
            return Some(TurnStart { row: top, moved });
        }
        Some(TurnStart { row: now.from + same as u64, moved })
    }

    /// The rows from `first` up to `first + count` that are still held, one line per row.
    pub(crate) fn rows(&self, first: u64, count: u32) -> Held {
        let oldest = self.oldest_row();
        let end = oldest + self.terminal.total_rows() as u64;
        let alternate = self.terminal.active_screen() == zeno_vt::Screen::Alternate;
        let from = first.max(oldest);
        let until = first.saturating_add(u64::from(count)).min(end);
        let covered = until.saturating_sub(from);
        if covered == 0 {
            return Held { lines: Vec::new(), from, oldest, end, alternate };
        }
        let start = u32::try_from(from - oldest).unwrap_or(u32::MAX);
        let last = start.saturating_add(u32::try_from(covered - 1).unwrap_or(u32::MAX));
        if usize::try_from(start).is_ok_and(|start| start < self.terminal.scrollback_rows()) {
            self.read_history();
        }
        let text = self.terminal.screen_text(start, last);
        // The formatter drops blank rows at the end of a range; a page keeps one line per row.
        let mut lines: Vec<String> =
            if text.is_empty() { Vec::new() } else { text.split('\n').map(String::from).collect() };
        lines.resize(usize::try_from(covered).unwrap_or(usize::MAX), String::new());
        Held { lines, from, oldest, end, alternate }
    }

    pub(crate) fn terminal(&self) -> &Terminal {
        &self.terminal
    }

    /// The bytes that bring a fresh terminal to this one's state, history included.
    pub(crate) fn replay(&self) -> Vec<u8> {
        self.read_history();
        self.terminal.replay()
    }

    /// The primary screen's history and visible rows as VT text: what a pane's saved scrollback
    /// holds. Cells, styles and links only, so a terminal fed it takes on no mode, no alternate
    /// screen and no half-written sequence of the program that drew them.
    pub(crate) fn history_text(&self) -> Vec<u8> {
        self.read_history();
        self.terminal.format_screen(
            zeno_vt::Screen::Primary,
            ScreenFormatOptions {
                format: Format::Vt,
                unwrap: true,
                trim: true,
                rows: Rows::All,
                extras: ScreenExtras::default(),
            },
        )
    }

    /// Puts `text`, saved by [`Screen::history_text`], into this new terminal's history and
    /// leaves the visible screen blank with the cursor at its top. Blank, because agent
    /// detection and the check for a draft read the visible screen, and would read what the
    /// last program drew there as the next one's.
    pub(crate) fn restore_history(&mut self, text: &[u8]) {
        if text.is_empty() {
            return;
        }
        drop(self.feed(text));
        // The pen and any link the text left open, then a line feed for every visible row: the
        // ones that reach the bottom scroll the text off the top.
        let mut clear = b"\x1b[0m\x1b]8;;\x1b\\\r".to_vec();
        clear.resize(clear.len() + usize::from(self.terminal.rows()), b'\n');
        clear.extend_from_slice(b"\x1b[H");
        drop(self.feed(&clear));
    }

    /// Writes `line`, which is Zeno's own, on a line of its own ahead of what the program draws.
    pub(crate) fn note(&mut self, line: &str) {
        drop(self.feed(format!("\x1b[2m{line}\x1b[0m\r\n").as_bytes()));
    }

    fn read_history(&self) {
        self.history_reads.set(self.history_reads.get() + 1);
    }

    pub(crate) fn compression_activity(&self) -> CompressionActivity {
        CompressionActivity {
            terminal: self.terminal.compression_activity(),
            history_reads: self.history_reads.get(),
        }
    }

    /// One bounded step of compressing the history: at most one page is compressed.
    pub(crate) fn compress_step(&mut self) -> CompressionStep {
        self.terminal.compress_step()
    }
}

/// Rows read from a pane's screen, numbered from the start of its history.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Held {
    /// One line per row, from `from`.
    pub(crate) lines: Vec<String>,
    /// The row the lines start at: the one asked for, or the oldest row held when that one has
    /// been trimmed.
    pub(crate) from: u64,
    /// The oldest row still held.
    pub(crate) oldest: u64,
    /// The row after the last one held.
    pub(crate) end: u64,
    alternate: bool,
}

/// What applying new settings came to.
#[derive(Debug)]
pub(crate) struct Settling {
    /// What to tell the program, which asked to hear when light turns dark or back.
    pub(crate) report: Option<&'static [u8]>,
    pub(crate) scrollback: Result<(), TerminalError>,
}

/// The most text one page of `pane read` holds: a quarter of the largest message, so an answer
/// never comes near the size a client refuses, however deep the scrollback.
pub(crate) const PAGE_BYTES: usize = 4 << 20;

/// Rows formatted per hold of the pane's lock while a page is read, so a long page stalls the
/// pane's output a batch at a time rather than for the whole page.
const PAGE_BATCH: u32 = 256;

/// The most rows a read of the last rows takes under one hold of the screen, so that output
/// arriving between finding the last row and reading up to it cannot move the last row; a hold
/// this short costs the pane's output well under a millisecond, where one across a 4 MiB read
/// would not.
pub(crate) const HELD_TAIL: u32 = 512;

/// A page of text from `first_row`, or from the oldest row held when that one has been
/// trimmed: `rows` of them, or to the last row when `rows` is zero, stopping short at `limit`
/// bytes. `read` reads a batch.
pub(crate) fn page(
    first_row: u64,
    rows: u32,
    limit: usize,
    mut read: impl FnMut(u64, u32) -> Held,
) -> proto::PaneText {
    let end = if rows == 0 { u64::MAX } else { first_row.saturating_add(u64::from(rows)) };
    let probe = read(first_row, 0);
    let (first_row, mut oldest_row, mut total_rows) = (probe.from, probe.oldest, probe.end);
    let mut text = String::new();
    let mut held: u32 = 0;
    let mut batch = PAGE_BATCH;
    loop {
        let next = first_row + u64::from(held);
        if next >= end {
            break;
        }
        let count = u32::try_from(end - next).unwrap_or(u32::MAX).min(batch);
        let Held { lines, from, oldest, end: total, alternate } = read(next, count);
        // Primary and alternate rows have independent numbering.
        if alternate != probe.alternate {
            break;
        }
        (oldest_row, total_rows) = (oldest, total);
        // Trimmed past `next` between two batches: the page ends where its rows stop running on.
        if lines.is_empty() || from != next {
            break;
        }
        let joined = lines.join("\n");
        let separator = usize::from(!text.is_empty() || held > 0);
        if text.len() + separator + joined.len() > limit {
            if held > 0 {
                break;
            }
            if count > 1 {
                batch = count / 2;
                continue;
            }
            // One row larger than a page on its own: as much of it as fits.
            let mut cut = limit;
            while !joined.is_char_boundary(cut) {
                cut -= 1;
            }
            text.push_str(&joined[..cut]);
            held = 1;
            break;
        }
        if separator == 1 {
            text.push('\n');
        }
        text.push_str(&joined);
        held += u32::try_from(lines.len()).unwrap_or(u32::MAX);
    }
    proto::PaneText {
        first_row,
        text,
        total_rows,
        rows: held,
        oldest_row,
        ..proto::PaneText::default()
    }
}

/// The last `last` rows ending at the last row with anything on it, stopping short at `limit`
/// bytes with the newest rows kept. The blank rest of the screen beneath a prompt is held as
/// rows, and is not what a reader asking for the newest ones wants.
///
/// Found from the bottom a batch at a time and read backwards from there, so no row older than
/// the ones sent is formatted.
pub(crate) fn last_page(
    last: u32,
    limit: usize,
    mut read: impl FnMut(u64, u32) -> Held,
) -> proto::PaneText {
    let tail = written_end(&mut read);
    newest_back_to(tail.written_end.saturating_sub(u64::from(last)), tail, limit, read)
}

/// The rows from `first` to the last row with anything on it, stopping short at `limit` bytes
/// with the newest rows kept: a turn's output, whose end is what its reader came for.
pub(crate) fn since(
    first: u64,
    limit: usize,
    mut read: impl FnMut(u64, u32) -> Held,
) -> proto::PaneText {
    let tail = written_end(&mut read);
    newest_back_to(first.min(tail.written_end), tail, limit, read)
}

/// Where a pane's rows end, for a reader of its newest ones.
#[derive(Debug, Clone, Copy)]
struct Tail {
    /// The row after the last one with anything on it.
    written_end: u64,
    /// The oldest row held.
    oldest: u64,
    /// The row after the last one held.
    held_end: u64,
}

fn written_end(read: &mut impl FnMut(u64, u32) -> Held) -> Tail {
    let probe = read(0, 0);
    let tail = |written_end| Tail { written_end, oldest: probe.oldest, held_end: probe.end };
    let mut end = probe.end;
    while end > probe.oldest {
        let from = end.saturating_sub(u64::from(PAGE_BATCH)).max(probe.oldest);
        let batch = read(from, u32::try_from(end - from).unwrap_or(PAGE_BATCH));
        if let Some(at) = batch.lines.iter().rposition(|line| !line.trim().is_empty()) {
            return tail(batch.from + at as u64 + 1);
        }
        end = from;
    }
    tail(probe.oldest)
}

/// The rows from `first` up to the written end, read backwards so that `limit` cuts the oldest.
fn newest_back_to(
    first: u64,
    tail: Tail,
    limit: usize,
    mut read: impl FnMut(u64, u32) -> Held,
) -> proto::PaneText {
    let oldest = first.max(tail.oldest);
    let mut newest_first: Vec<String> = Vec::new();
    let mut bytes = 0;
    let mut first_row = tail.written_end;
    'reading: while first_row > oldest {
        let from = first_row.saturating_sub(u64::from(PAGE_BATCH)).max(oldest);
        let lines = read(from, u32::try_from(first_row - from).unwrap_or(PAGE_BATCH)).lines;
        if lines.is_empty() {
            break;
        }
        for line in lines.into_iter().rev() {
            let separator = usize::from(!newest_first.is_empty());
            if bytes + separator + line.len() > limit {
                break 'reading;
            }
            bytes += separator + line.len();
            newest_first.push(line);
            first_row -= 1;
        }
    }
    newest_first.reverse();
    let rows = u32::try_from(newest_first.len()).unwrap_or(u32::MAX);
    let text = newest_first.join("\n");
    proto::PaneText {
        first_row,
        text,
        total_rows: tail.held_end,
        rows,
        oldest_row: tail.oldest,
        ..proto::PaneText::default()
    }
}

/// One cell's size in pixels, zero while no surface has said.
fn cell_pixels(grid: Grid) -> (u32, u32) {
    (
        u32::from(grid.width_px) / u32::from(grid.cols.max(1)),
        u32::from(grid.height_px) / u32::from(grid.rows.max(1)),
    )
}

#[cfg(test)]
impl Screen {
    /// A screen with the settings a daemon nobody has configured gives a pane.
    pub(crate) fn for_tests(grid: Grid) -> Screen {
        let settings = proto::Settings::default();
        let settled = Settled {
            generation: 0,
            appearance: Appearance::of(&settings),
            scrollback: scrollback_bytes(&settings),
            scroll_multiplier: 1.0,
            commands: CommandSettings::of(&settings),
        };
        Screen::new(grid, &settled).expect("a terminal")
    }

    pub(crate) fn set_theme_for_tests(&mut self, foreground: u32, background: u32) {
        let palette = proto::Palette { foreground, background, ..proto::Palette::default() };
        let settings = proto::Settings { palette: Some(palette), ..proto::Settings::default() };
        self.appear(&Appearance::of(&settings));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(generation: u64, settings: &proto::Settings) -> Settled {
        Settled {
            generation,
            appearance: Appearance::of(settings),
            scrollback: scrollback_bytes(settings),
            scroll_multiplier: 1.0,
            commands: CommandSettings::of(settings),
        }
    }

    #[test]
    fn settings_older_than_the_ones_applied_are_ignored() {
        let grid = Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 };
        let mut screen =
            Screen::new(grid, &settled(1, &proto::Settings::default())).expect("a terminal");
        screen.feed(b"\x1b[?2031h");
        let turned = screen.settle(&settled(3, &palette(proto::ColorScheme::Light)));
        assert_eq!(turned.and_then(|settling| settling.report), Some(&b"\x1b[?997;2n"[..]));
        assert!(screen.settle(&settled(2, &palette(proto::ColorScheme::Dark))).is_none());
        let again = screen.settle(&settled(4, &palette(proto::ColorScheme::Light)));
        assert_eq!(again.and_then(|settling| settling.report), None, "light was light already");
    }

    /// A pane whose image upload was cut off between two chunks, with the shell back at its
    /// prompt.
    fn upload_cut_off() -> Screen {
        let grid = Grid { cols: 20, rows: 3, width_px: 200, height_px: 60 };
        let mut screen =
            Screen::new(grid, &settled(1, &proto::Settings::default())).expect("a terminal");
        screen.feed(b"\x1b_Ga=t,f=32,s=1,v=1,i=7,q=2,m=1;AAAA\x1b\\");
        screen.feed(b"\r\n$ ");
        assert!(screen.terminal.kitty_image_loading(), "libghostty keeps it arriving");
        screen
    }

    #[test]
    fn an_upload_cut_off_is_let_go_once_it_has_stopped_growing_for_a_while() {
        let mut screen = upload_cut_off();
        screen.forget_kitty_images(Instant::now() + LOADING_GRACE / 2);
        assert!(screen.terminal.kitty_image_loading(), "a pause is not a program gone");

        screen.forget_kitty_images(Instant::now() + LOADING_GRACE);
        assert!(!screen.terminal.kitty_image_loading(), "the upload was let go");
    }

    #[test]
    fn an_upload_still_growing_is_spared() {
        let mut screen = upload_cut_off();
        let paused = Instant::now() + LOADING_GRACE;
        screen.feed(b"\x1b_Gm=1;AAAA\x1b\\");
        screen.forget_kitty_images(paused);
        assert!(screen.terminal.kitty_image_loading(), "it grew just now");
    }

    fn palette(scheme: proto::ColorScheme) -> proto::Settings {
        proto::Settings {
            palette: Some(proto::Palette {
                entries: vec![0x11_22_33],
                foreground: 0xff_ff_ff,
                background: 0x10_20_30,
                cursor: None,
                scheme: scheme.into(),
            }),
            ..proto::Settings::default()
        }
    }

    #[test]
    fn a_short_palette_keeps_libghostty_for_the_entries_it_leaves_out() {
        let appearance = Appearance::of(&palette(proto::ColorScheme::Dark));
        assert_eq!(appearance.palette[0], Rgb { r: 0x11, g: 0x22, b: 0x33 });
        assert_eq!(appearance.palette[1..], builtin_palette()[1..]);
        assert_eq!(appearance.background, Some(Rgb { r: 0x10, g: 0x20, b: 0x30 }));
        assert_eq!(appearance.scheme, Some(ColorScheme::Dark));
    }

    #[test]
    fn clipboard_access_is_claimed_only_while_writes_are_allowed() {
        let allowed = Appearance::of(&proto::Settings::default()).answers();
        assert!(allowed.primary_attributes.1.contains(&52));
        let denied = Appearance::of(&proto::Settings {
            clipboard_write: Some(false),
            ..proto::Settings::default()
        })
        .answers();
        assert!(!denied.primary_attributes.1.contains(&52));
        assert!(denied.primary_attributes.1.contains(&22), "only clipboard access goes");
    }

    #[test]
    fn a_page_of_text_counts_from_the_oldest_row() {
        let grid = Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 };
        let mut screen =
            Screen::new(grid, &settled(0, &proto::Settings::default())).expect("a terminal");
        screen.feed(b"a\r\nb\r\nc\r\nd\r\ne");
        let read = |first_row, rows| page(first_row, rows, PAGE_BYTES, |at, n| screen.rows(at, n));
        let two = read(1, 2);
        assert_eq!((two.first_row, two.text.as_str(), two.total_rows, two.rows), (1, "b\nc", 5, 2));
        assert_eq!(read(3, 0).text, "d\ne", "zero rows reads to the end");
    }

    #[test]
    fn output_and_a_resize_move_the_content_count_and_title_writes_are_counted() {
        let grid = Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 };
        let mut screen =
            Screen::new(grid, &settled(0, &proto::Settings::default())).expect("a terminal");
        screen.feed(b"hello");
        let written = screen.content_seq();
        screen.resize(Grid { cols: 10, ..grid }).expect("a resize");
        assert!(screen.content_seq() > written, "a resize rewraps the screen");
        screen.feed(b"\x1b]2;same\x07\x1b]0;same\x07");
        assert_eq!(screen.title_writes(), 2, "a repeated title is still a write");
    }

    #[test]
    fn the_last_agents_title_is_not_read_until_another_is_written() {
        let grid = Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 };
        let mut screen =
            Screen::new(grid, &settled(0, &proto::Settings::default())).expect("a terminal");
        screen.feed(b"\x1b]2;old agent\x07");
        assert_eq!(screen.detected_title(), "old agent");
        screen.inherit_title();
        assert_eq!(screen.detected_title(), "", "the last agent's");
        screen.feed(b"\x1b]2;old agent\x07");
        assert_eq!(screen.detected_title(), "old agent", "written again, by whoever runs now");
    }

    /// What a daemon taking a pane over does with the replay, which is also what an attaching
    /// surface's terminal does: the program was partway through a color when it was composed.
    #[test]
    fn a_pane_rebuilt_from_a_replay_finishes_the_sequence_it_was_inside() {
        let grid = Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 };
        let new_screen =
            || Screen::new(grid, &settled(0, &proto::Settings::default())).expect("a terminal");
        let mut source = new_screen();
        source.feed(b"$ \x1b[38;5;");

        let mut taken_over = new_screen();
        taken_over.feed(&source.terminal().replay());
        for screen in [&mut source, &mut taken_over] {
            screen.feed(b"1mred");
        }

        let shown = |screen: &Screen| screen.rows(screen.oldest_row(), 3).lines;
        assert_eq!(shown(&taken_over), shown(&source));
        assert_eq!(shown(&taken_over)[0], "$ red");
    }

    /// A pane taken over from `source` as a handoff takes it: its replay, numbered from the
    /// oldest row the source hands over.
    fn handed_over(source: &Screen, grid: Grid) -> Screen {
        let mut taken_over =
            Screen::new(grid, &settled(0, &proto::Settings::default())).expect("a terminal");
        taken_over.take_over(&source.terminal().replay(), source.handed_over_oldest_row());
        taken_over
    }

    /// The replay's reset discards the blank screen the new terminal started with, which must
    /// not count: a pane with nothing trimmed still starts at row 0.
    #[test]
    fn a_handoff_keeps_row_numbers_when_nothing_was_trimmed() {
        let grid = Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 };
        let mut source =
            Screen::new(grid, &settled(0, &proto::Settings::default())).expect("a terminal");
        source.feed(b"a\r\nb\r\nc\r\nd");
        assert_eq!(source.oldest_row(), 0);

        let taken_over = handed_over(&source, grid);
        assert_eq!(taken_over.oldest_row(), 0);
        assert_eq!(taken_over.rows(0, 4).lines, source.rows(0, 4).lines);
    }

    /// Fewer rows trimmed than the screen is high, which subtracting the discarded screen from
    /// took below zero.
    #[test]
    fn a_handoff_keeps_row_numbers_when_fewer_rows_than_a_screen_were_trimmed() {
        let grid = Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 };
        let mut source =
            Screen::new(grid, &settled(0, &proto::Settings::default())).expect("a terminal");
        source.feed(b"a\r\nb\r\nc\r\nd\x1b[3J");
        let oldest = source.oldest_row();
        assert!(oldest > 0 && oldest < u64::from(grid.rows), "trimmed {oldest}");

        let taken_over = handed_over(&source, grid);
        assert_eq!(taken_over.oldest_row(), oldest);
        assert_eq!(taken_over.rows(oldest, 3).lines, source.rows(oldest, 3).lines);
    }

    /// Taken over while the alternate screen shows, the primary screen's rows keep their
    /// numbers once the program leaves it.
    #[test]
    fn a_handoff_on_the_alternate_screen_keeps_the_primary_screens_row_numbers() {
        let grid = Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 };
        let mut source =
            Screen::new(grid, &settled(0, &proto::Settings::default())).expect("a terminal");
        source.feed(b"a\r\nb\r\nc\r\nd\x1b[?1049h");

        let mut taken_over = handed_over(&source, grid);
        for screen in [&mut source, &mut taken_over] {
            screen.feed(b"\x1b[?1049l");
        }
        assert_eq!(taken_over.oldest_row(), source.oldest_row());
        assert_eq!(taken_over.rows(0, 4).lines, source.rows(0, 4).lines);
    }

    /// Rows trimmed from the primary screen before the program entered the alternate one still
    /// count once a pane handed over on the alternate screen goes back to the primary.
    #[test]
    fn a_handoff_on_the_alternate_screen_keeps_rows_trimmed_before_it() {
        let grid = Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 };
        let mut source =
            Screen::new(grid, &settled(0, &proto::Settings::default())).expect("a terminal");
        source.feed(b"a\r\nb\r\nc\r\nd\r\ne\r\nf\x1b[3J");
        let trimmed = source.oldest_row();
        assert!(trimmed > 0, "the history was erased");
        source.feed(b"\x1b[?1049h");

        let mut taken_over = handed_over(&source, grid);
        for screen in [&mut source, &mut taken_over] {
            screen.feed(b"\x1b[?1049l");
        }
        assert_eq!(source.oldest_row(), trimmed);
        assert_eq!(taken_over.oldest_row(), trimmed);
        assert_eq!(taken_over.rows(trimmed, 3).lines, source.rows(trimmed, 3).lines);
    }

    /// A pane nobody configured keeps 50 MB of history, as the surface drawing it does, and a
    /// configured limit still trims.
    #[test]
    fn history_is_kept_to_the_default_limit_or_the_one_configured() {
        let grid = Grid { cols: 80, rows: 24, width_px: 0, height_px: 0 };
        // About 20 MB of pages, which the 10 MB this default used to be would have trimmed.
        let lines: Vec<u8> =
            (0..30_000).flat_map(|n| format!("line {n}\r\n").into_bytes()).collect();
        let oldest_row_under = |settings: &proto::Settings| {
            let mut screen = Screen::new(grid, &settled(0, settings)).expect("a terminal");
            screen.feed(&lines);
            (screen.oldest_row(), screen.terminal().memory_usage().primary.resident_bytes)
        };

        assert_eq!(scrollback_bytes(&proto::Settings::default()), 50_000_000);
        let (oldest, resident_bytes) = oldest_row_under(&proto::Settings::default());
        assert_eq!(oldest, 0, "nothing trimmed");
        assert!(resident_bytes > 10_000_000, "{resident_bytes} bytes of history");

        let small = proto::Settings { scrollback_bytes: Some(1_000_000), ..Default::default() };
        assert!(oldest_row_under(&small).0 > 0, "a configured limit trims");
    }

    /// A screen with several pages of history, compressed when asked.
    fn with_history(compressed: bool) -> Screen {
        let mut screen = Screen::for_tests(Grid { cols: 80, rows: 24, width_px: 0, height_px: 0 });
        let lines: Vec<u8> =
            (0..10_000).flat_map(|n| format!("line {n}\r\n").into_bytes()).collect();
        screen.feed(&lines);
        if compressed {
            compress(&mut screen);
        }
        screen
    }

    fn compress(screen: &mut Screen) {
        while screen.compress_step() == CompressionStep::Pending {}
        assert!(screen.terminal().memory_usage().primary.compressed_pages > 0);
    }

    /// Compression changes what the history costs and nothing a reader is told.
    #[test]
    fn a_compressed_pane_reads_as_a_raw_one_does() {
        let (compressed, raw) = (with_history(true), with_history(false));
        let read = |screen: &Screen| {
            [
                page(0, 0, PAGE_BYTES, |at, n| screen.rows(at, n)),
                page(4_000, 300, PAGE_BYTES, |at, n| screen.rows(at, n)),
                last_page(700, PAGE_BYTES, |at, n| screen.rows(at, n)),
                since(9_000, PAGE_BYTES, |at, n| screen.rows(at, n)),
            ]
        };
        assert_eq!(read(&compressed), read(&raw));
        assert_eq!(compressed.oldest_row(), raw.oldest_row());
    }

    #[test]
    fn searching_history_keeps_pages_compressed() {
        let screen = Mutex::new(with_history(true));
        let lock = || screen.lock().unwrap();
        let before = lock().terminal().memory_usage().primary.compressed_pages;
        // SAFETY: this mutex owns the same terminal for the duration of the search.
        let found = unsafe {
            zeno_vt::search::find("LINE 100", lock, |screen| {
                (screen.terminal(), screen.oldest_row())
            })
        }
        .unwrap();
        assert!(!found.alternate);
        assert!(found.rows.contains(&100));
        assert!(found.rows.contains(&1000));
        assert_eq!(lock().terminal().memory_usage().primary.compressed_pages, before);
    }

    #[test]
    fn a_compressed_pane_resizes_and_is_handed_over_as_a_raw_one_is() {
        let narrow = Grid { cols: 7, rows: 24, width_px: 0, height_px: 0 };
        let all = |screen: &Screen| page(0, 0, PAGE_BYTES, |at, n| screen.rows(at, n));

        let (mut compressed, mut raw) = (with_history(true), with_history(false));
        for screen in [&mut compressed, &mut raw] {
            screen.resize(narrow).expect("a resize");
        }
        assert_eq!(all(&compressed), all(&raw));

        let (compressed, raw) = (with_history(true), with_history(false));
        let grid = Grid { cols: 80, rows: 24, width_px: 0, height_px: 0 };
        assert_eq!(all(&handed_over(&compressed, grid)), all(&handed_over(&raw, grid)));
    }

    fn restored(source: &Screen, grid: Grid) -> Screen {
        let mut screen = Screen::for_tests(grid);
        screen.restore_history(&source.history_text());
        screen
    }

    /// Every row a screen holds, without the blank ones at its end.
    fn lines(screen: &Screen) -> Vec<String> {
        let mut lines = screen.rows(0, u32::MAX).lines;
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    #[test]
    fn saved_history_comes_back_above_a_blank_screen() {
        let grid = Grid { cols: 20, rows: 4, width_px: 0, height_px: 0 };
        let mut source = Screen::for_tests(grid);
        source.feed(b"one\r\n\x1b[1;31mred\x1b[0m plain\r\n");
        source.feed(b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\\r\n");
        source.feed("wide \u{65e5}\u{672c}\r\n".as_bytes());
        source.feed(b"a line long enough to wrap onto a second row\r\n\r\nlast");

        let back = restored(&source, grid);
        assert_eq!(lines(&back), lines(&source));
        assert_eq!(back.history_text(), source.history_text(), "styles and links are kept");

        let history = back.terminal().scrollback_rows() as u64;
        assert_eq!(history, lines(&source).len() as u64, "every restored row is history");
        assert_eq!(back.rows(history, 4).lines, ["", "", "", ""]);
        let cursor = back.terminal().cursor();
        assert_eq!((cursor.column, cursor.row), (0, 0));
    }

    #[test]
    fn a_restored_pane_takes_on_nothing_but_its_programs_text() {
        let grid = Grid { cols: 20, rows: 4, width_px: 0, height_px: 0 };
        let mut source = Screen::for_tests(grid);
        source.feed(b"before\r\n\x1b[?2004h\x1b[?1000h\x1b[>1u\x1b[4m");
        source.feed(b"\x1b[?1049hon the alternate screen\x1b]0;half a tit");

        let mut back = restored(&source, grid);
        let terminal = back.terminal();
        assert_eq!(terminal.active_screen(), zeno_vt::Screen::Primary);
        assert!(!terminal.mouse_tracking());
        assert!(!terminal.mode(zeno_vt::Mode::BRACKETED_PASTE));
        assert_eq!(lines(&back), ["before"]);

        back.feed(b"the new shell");
        assert_eq!(lines(&back), ["before", "the new shell"], "none of it is swallowed");
        assert_eq!(back.history_text(), b"before\r\nthe new shell", "and it is drawn plain");
    }

    #[test]
    fn a_pane_with_nothing_saved_starts_as_any_new_pane() {
        let grid = Grid { cols: 20, rows: 4, width_px: 0, height_px: 0 };
        let mut screen = Screen::for_tests(grid);
        screen.restore_history(&Screen::for_tests(grid).history_text());
        assert_eq!(screen.content_seq(), 0);
        assert_eq!(screen.terminal().scrollback_rows(), 0);
    }

    #[test]
    fn restored_history_is_compressed_and_read_as_any_other() {
        let source = with_history(false);
        let mut back = restored(&source, Grid { cols: 80, rows: 24, width_px: 0, height_px: 0 });
        compress(&mut back);
        assert_eq!(lines(&back), lines(&source));
    }

    #[test]
    fn compression_leaves_a_stored_image_and_one_still_arriving_alone() {
        let mut screen = with_history(false);
        screen.feed(b"\x1b_Ga=T,f=32,s=1,v=1,i=5,q=2;AAAAAA==\x1b\\");
        screen.feed(b"\x1b_Ga=t,f=32,s=1,v=1,i=7,q=2,m=1;AAAA\x1b\\");
        let stored = screen.terminal().memory_usage().primary.image_bytes;
        assert!(stored > 0, "the first image was stored");

        compress(&mut screen);
        assert_eq!(screen.terminal().memory_usage().primary.image_bytes, stored);
        assert!(screen.terminal().kitty_image_loading(), "the second is still arriving");
    }

    #[test]
    fn a_page_has_a_line_for_every_row_even_a_blank_one() {
        let grid = Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 };
        let mut screen =
            Screen::new(grid, &settled(0, &proto::Settings::default())).expect("a terminal");
        screen.feed(b"a\r\n\r\n\r\nb");
        assert_eq!(screen.rows(0, 3).lines, ["a", "", ""]);
        assert_eq!(screen.rows(1, 2).lines, ["", ""]);
    }

    /// A pane of `rows` rows, each `width` bytes, read the way a pane's screen is.
    fn rows_of(width: usize, rows: u64) -> impl FnMut(u64, u32) -> Held {
        held_from(width, 0, rows)
    }

    /// A pane holding rows `oldest` up to `end`, those above trimmed, each `width` bytes.
    fn held_from(width: usize, oldest: u64, end: u64) -> impl FnMut(u64, u32) -> Held {
        move |first, count| {
            let from = first.max(oldest);
            let until = end.min(first + u64::from(count)).max(from);
            let lines = (from..until).map(|row| format!("{row:0width$}")).collect();
            Held { lines, from, oldest, end, alternate: false }
        }
    }

    /// A row keeps its number as the rows above it are trimmed, and a read from a trimmed row
    /// starts at the oldest still held.
    #[test]
    fn rows_are_numbered_from_the_start_of_history() {
        let read = page(940, 3, PAGE_BYTES, held_from(9, 900, 1_000));
        assert_eq!((read.first_row, read.text.as_str()), (940, "000000940\n000000941\n000000942"));
        let trimmed = page(10, 2, PAGE_BYTES, held_from(9, 900, 1_000));
        assert_eq!((trimmed.first_row, trimmed.rows, trimmed.oldest_row), (900, 0, 900));
        let from_trimmed = page(899, 2, PAGE_BYTES, held_from(9, 900, 1_000));
        assert_eq!((from_trimmed.first_row, from_trimmed.text.as_str()), (900, "000000900"));
        let turn = since(850, PAGE_BYTES, held_from(9, 900, 1_000));
        assert_eq!((turn.first_row, turn.rows, turn.total_rows), (900, 100, 1_000));
        let newest = last_page(2, PAGE_BYTES, held_from(9, 900, 1_000));
        assert_eq!((newest.first_row, newest.oldest_row), (998, 900));
    }

    #[test]
    fn a_page_does_not_join_alternate_rows_to_primary_history() {
        let mut screen = Screen::for_tests(Grid { cols: 20, rows: 3, width_px: 0, height_px: 0 });
        screen.feed(b"first\r\nsecond\r\nthird\r\nfourth\r\nfifth\r\n\x1b[?1049h\x1b[Halternate");
        let mut reads = 0;
        let text = page(0, 0, PAGE_BYTES, |first, count| {
            if reads == 2 {
                screen.feed(b"\x1b[?1049lleft");
            }
            reads += 1;
            screen.rows(first, count)
        });
        assert_eq!(text.rows, 3);
        assert_eq!(text.text.trim_end(), "alternate");
        assert_eq!(text.total_rows, 3);
    }

    #[test]
    fn a_page_stops_before_the_batch_that_would_take_it_past_its_limit() {
        let full = page(0, 0, 10 * 1024, rows_of(9, 100_000));
        assert!(full.text.len() <= 10 * 1024);
        assert_eq!(full.rows as usize, full.text.split('\n').count());
        assert_eq!(
            full.text.split('\n').next_back(),
            Some(format!("{:09}", full.rows - 1).as_str())
        );
        assert_eq!(full.total_rows, 100_000);
    }

    #[test]
    fn the_last_rows_are_the_newest_that_fit() {
        let newest = last_page(3, PAGE_BYTES, rows_of(9, 1_000));
        assert_eq!(newest.text, "000000997\n000000998\n000000999");
        assert_eq!((newest.first_row, newest.rows, newest.total_rows), (997, 3, 1_000));
        let cut = last_page(1_000, 30, rows_of(9, 1_000));
        assert_eq!(cut.text, "000000997\n000000998\n000000999", "the newest kept, not the oldest");
        assert_eq!(last_page(5, PAGE_BYTES, rows_of(9, 0)).text, "");
    }

    #[test]
    fn a_turn_reads_from_its_first_row_and_keeps_the_newest_when_it_is_too_long() {
        let turn = since(997, PAGE_BYTES, rows_of(9, 1_000));
        assert_eq!(turn.text, "000000997\n000000998\n000000999");
        assert_eq!((turn.first_row, turn.rows), (997, 3));
        let cut = since(0, 30, rows_of(9, 1_000));
        assert_eq!(cut.first_row, 997, "the newest kept, not the oldest");
        assert_eq!(since(2_000, PAGE_BYTES, rows_of(9, 1_000)).rows, 0, "a turn past the end");
    }

    #[test]
    fn a_turn_start_follows_its_rows_when_history_rewraps() {
        let grid = Grid { cols: 10, rows: 3, width_px: 0, height_px: 0 };
        let mut screen = Screen::for_tests(grid);
        screen.feed(b"012345678901234567890123456789\r\nprior\r\nsteady\r\nprompt");
        screen.mark_turn();
        screen.feed(b"\r\x1b[Kreport\r\nlast");
        let before = screen.turn_start().unwrap();
        assert_eq!(screen.rows(before.row, 1).lines, ["report"]);

        screen.resize(Grid { cols: 30, ..grid }).unwrap();
        let after = screen.turn_start().unwrap();
        assert_eq!(after, TurnStart { row: before.row - 2, moved: true });
        assert_eq!(screen.rows(after.row, 2).lines, ["report", "last"]);
    }

    #[test]
    fn a_pruned_turn_mark_falls_back_to_its_old_row_number() {
        let mut screen = Screen::for_tests(Grid { cols: 10, rows: 3, width_px: 0, height_px: 0 });
        screen.feed(b"prior\r\nsteady\r\nprompt");
        screen.mark_turn();
        screen.feed(b"\r\x1b[Kreport\r\nsecond\r\nthird\r\nfourth\r\nfifth");
        let before = screen.turn_start().unwrap();
        screen.feed(b"\x1b[3J");

        assert!(screen.terminal.tracked_screen_row().is_none());
        let after = screen.turn_start().unwrap();
        assert!(after.row <= before.row && before.row < screen.oldest_row());
        assert_eq!(after, TurnStart { row: 0, moved: false });
    }

    #[test]
    fn a_first_batch_over_the_limit_is_halved_and_one_huge_row_is_cut() {
        let halved = page(0, 0, 100, rows_of(9, 1_000));
        assert_eq!(halved.rows, 8, "eight 9-byte rows and their newlines fit in 100 bytes");
        let cut = page(5, 0, 100, rows_of(1_000, 10));
        assert_eq!((cut.rows, cut.text.len()), (1, 100));
    }
}
