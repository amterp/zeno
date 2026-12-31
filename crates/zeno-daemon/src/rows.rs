//! Rows, and how they reach a terminal (`docs/pane-types.md`, section 5.2).
//!
//! A pane that holds rows is a list of them, and this turns one list into the terminal output
//! that puts it on the screen, sending only the rows that differ from those already there.

use std::fmt::Write as _;

use zeno_core::diagnostics::log;
use zeno_core::fields;

use crate::pane_screen::PaneScreen;
use crate::pty::Grid;
use crate::screen::Screen;

/// Before the first row: the alternate screen, which has no history for frames to fill, with
/// no wrapping, so a row cannot spill onto the next, and clusters measured as [`zeno_vt::clusters`]
/// measures them. The cursor is hidden, since nothing takes text.
const BEGIN: &str = "\x1b[?1049h\x1b[?7l\x1b[?2027h\x1b[?25l";

/// Around a frame, so that a surface shows all of it at once (mode 2026).
const FRAME: (&str, &str) = ("\x1b[?2026h", "\x1b[?2026l");

/// One row of a pane that holds rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) spans: Vec<Span>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) text: String,
    pub(crate) style: Style,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Style {
    pub(crate) bold: bool,
    pub(crate) dim: bool,
}

impl Row {
    pub(crate) fn plain(text: impl Into<String>) -> Row {
        Row { spans: vec![Span { text: text.into(), style: Style::default() }] }
    }

    pub(crate) fn dim(text: impl Into<String>) -> Row {
        let style = Style { dim: true, ..Style::default() };
        Row { spans: vec![Span { text: text.into(), style }] }
    }

    /// The row as terminal output, cut to `cols` cells. Control characters are dropped, so text
    /// from anywhere, such as a file's name, stays on its row and changes nothing else.
    fn encoded(&self, cols: u16) -> String {
        let mut text = String::new();
        // Each style, and where in `text` it stops.
        let mut styles = Vec::new();
        for span in &self.spans {
            text.extend(span.text.chars().filter(|c| !c.is_control()));
            styles.push((text.len(), span.style));
        }
        let mut styles = styles.into_iter().peekable();
        let (mut at, mut left) = (0, cols);
        let mut current = None;
        let mut encoded = String::new();
        for (cluster, width) in zeno_vt::clusters(&text) {
            // A cluster of no width would join the last cell of a full row.
            let fits = left.checked_sub(width.into()).filter(|_| left > 0);
            let Some(after) = fits else { break };
            left = after;
            while styles.next_if(|(stop, _)| *stop <= at).is_some() {}
            let style = styles.peek().map(|(_, style)| *style);
            if style != current {
                encoded.push_str(style.unwrap_or_default().sequence());
                current = style;
            }
            encoded.push_str(cluster);
            at += cluster.len();
        }
        encoded
    }
}

impl Style {
    fn sequence(self) -> &'static str {
        match (self.bold, self.dim) {
            (false, false) => "\x1b[0m",
            (true, false) => "\x1b[0;1m",
            (false, true) => "\x1b[0;2m",
            (true, true) => "\x1b[0;1;2m",
        }
    }
}

/// What a pane that holds rows shows, and what of it is on the screen.
#[derive(Debug, Default)]
pub(crate) struct Drawing {
    rows: Vec<Row>,
    /// What went wrong with the code behind the rows, on the bottom row of the pane.
    notice: Option<String>,
    /// Each screen row as it was last sent. Empty when nothing is known to be on the screen.
    shown: Vec<String>,
    begun: bool,
}

impl Drawing {
    pub(crate) fn set_rows(&mut self, rows: Vec<Row>) {
        self.rows = rows;
    }

    pub(crate) fn set_notice(&mut self, notice: Option<String>) {
        self.notice = notice;
    }

    /// Sends the rows that differ from those on the screen.
    pub(crate) fn draw(&mut self, pane: &PaneScreen) {
        let mut screen = pane.screen();
        self.draw_locked(&mut screen, pane.grid());
    }

    /// Lays the rows out again at a size the terminal has just taken, whatever it then shows.
    pub(crate) fn redraw_locked(&mut self, screen: &mut Screen, grid: Grid) {
        self.shown.clear();
        self.draw_locked(screen, grid);
    }

    fn draw_locked(&mut self, screen: &mut Screen, grid: Grid) {
        let output = self.frame(grid);
        if output.is_empty() {
            return;
        }
        let happened = screen.output(output.as_bytes());
        if !happened.is_empty() {
            log::warn(
                "daemon.rows.answered",
                fields! {
                    "effects" => happened.len(),
                    "impact" => "what the pane's rows made its terminal ask for is dropped",
                    "check" => "this is a bug in how rows are drawn: control characters never \
                                reach the terminal",
                },
            );
        }
    }

    fn frame(&mut self, grid: Grid) -> String {
        let height = usize::from(grid.rows);
        let mut wanted: Vec<String> =
            self.rows.iter().take(height).map(|row| row.encoded(grid.cols)).collect();
        wanted.resize(height, String::new());
        if let (Some(notice), Some(bottom)) = (&self.notice, wanted.last_mut()) {
            *bottom = Row::dim(notice.as_str()).encoded(grid.cols);
        }

        let mut frame = String::new();
        for (index, row) in wanted.iter().enumerate() {
            if self.shown.get(index) == Some(row) {
                continue;
            }
            // Erased before it is written: erasing after a full row would take its last cell.
            let _ = write!(frame, "\x1b[{};1H\x1b[0m\x1b[2K{row}", index + 1);
        }
        if frame.is_empty() {
            return frame;
        }
        let begin = if self.begun { "" } else { BEGIN };
        self.begun = true;
        self.shown = wanted;
        format!("{}{begin}{frame}\x1b[0m{}", FRAME.0, FRAME.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: Grid = Grid { cols: 6, rows: 3, width_px: 0, height_px: 0 };

    fn shown(screen: &Screen) -> Vec<String> {
        screen.rows(screen.oldest_row(), u32::from(GRID.rows)).lines
    }

    #[test]
    fn only_the_rows_that_changed_are_sent() {
        let mut drawing = Drawing::default();
        drawing.set_rows(vec![Row::plain("one"), Row::plain("two")]);
        assert!(drawing.frame(GRID).contains("one"));
        assert_eq!(drawing.frame(GRID), "", "the same rows send nothing");

        drawing.set_rows(vec![Row::plain("one"), Row::plain("2")]);
        let frame = drawing.frame(GRID);
        assert!(frame.contains("\x1b[2;1H") && !frame.contains("one"), "{frame:?}");
    }

    #[test]
    fn a_row_keeps_to_its_own_line_and_width() {
        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_rows(vec![
            Row::plain("a\r\n\x1b[2Jbcdefgh"),
            Row::plain("日本語字"),
            Row::plain("last"),
        ]);
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["a[2Jbc", "日本語", "last"]);
    }

    /// A terminal joins them whatever their styles, so what they take is measured joined too.
    #[test]
    fn a_character_split_between_two_spans_is_drawn_whole_in_the_first_ones_style() {
        let bold = Style { bold: true, ..Style::default() };
        let row = |first: &str, second: &str| Row {
            spans: vec![
                Span { text: first.into(), style: bold },
                Span { text: second.into(), style: Style::default() },
            ],
        };
        assert_eq!(row("e", "\u{301}f").encoded(6), "\x1b[0;1me\u{301}\x1b[0mf");

        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_rows(vec![row("abcd\u{2764}", "\u{fe0f}x")]);
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen)[0], "abcd\u{2764}\u{fe0f}");
    }

    #[test]
    fn a_notice_takes_the_bottom_row_and_gives_it_back() {
        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_rows(vec![Row::plain("a"), Row::plain("b"), Row::plain("c")]);
        drawing.set_notice(Some("gone".into()));
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["a", "b", "gone"]);
        drawing.set_notice(None);
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["a", "b", "c"]);
    }
}
