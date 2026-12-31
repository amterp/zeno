//! Rows, and how they reach a terminal (`docs/pane-types.md`, section 5.2).
//!
//! A pane that holds rows is a list of them, and this turns one list into the terminal output
//! that puts it on the screen, sending only the rows that differ from those already there.

use std::fmt::Write as _;

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_rows::{Color, Cursor, Frame, FrameRow, NamedColor, Row, Span, Style};

use crate::pane_screen::PaneScreen;
use crate::pty::Grid;
use crate::screen::Screen;

/// Before the first row: the alternate screen, which has no history for frames to fill, with
/// no wrapping, so a row cannot spill onto the next, and clusters measured as [`zeno_vt::clusters`]
/// measures them. The cursor is hidden until something takes text.
const BEGIN: &str = "\x1b[?1049h\x1b[?7l\x1b[?2027h\x1b[?25l";

/// Around a frame, so that a surface shows all of it at once (mode 2026).
const FRAME: (&str, &str) = ("\x1b[?2026h", "\x1b[?2026l");

/// The highlight of a list's selected item, where its spans have no color of their own.
const SELECTED: Style = Style {
    fg: Some(Color::Theme { named: NamedColor::Black, bright: false }),
    bg: Some(Color::Theme { named: NamedColor::White, bright: false }),
    bold: false,
    dim: false,
};

/// A row as terminal output, cut to `cols` cells. The part on its right keeps to the right edge,
/// and what is on the left is cut before it.
fn encoded(row: &FrameRow, cols: u16) -> String {
    let base = if row.selected { SELECTED } else { Style::default() };
    // Erased before it is written: erasing after a full row would take its last cell. It erases
    // in the color of the highlight, which reaches the edge without spaces for a copy to pick up.
    let mut encoded = format!("{}\x1b[2K", sequence(base));
    let Row { spans, right, .. } = &row.row;
    let (right, right_cols) = cut(right, base, cols);
    let gap = u16::from(right_cols > 0);
    let (left, _) = cut(spans, base, cols.saturating_sub(right_cols + gap));
    encoded.push_str(&left);
    if right_cols > 0 {
        let _ = write!(encoded, "\x1b[{}G{right}", cols - right_cols + 1);
    }
    encoded
}

/// The spans as terminal output of at most `cols` cells, and how many it takes. Control
/// characters are dropped, so text from anywhere, such as a file's name, stays on its row and
/// changes nothing else.
fn cut(spans: &[Span], base: Style, cols: u16) -> (String, u16) {
    let mut text = String::new();
    // Each style, and where in `text` it stops.
    let mut styles = Vec::new();
    for span in spans {
        text.extend(printed(&span.text));
        let Style { fg, bg, bold, dim } = span.style;
        let style = Style { fg: fg.or(base.fg), bg: bg.or(base.bg), bold, dim };
        styles.push((text.len(), style));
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
            encoded.push_str(&sequence(style.unwrap_or(base)));
            current = style;
        }
        encoded.push_str(cluster);
        at += cluster.len();
    }
    (encoded, cols - left)
}

fn printed(text: &str) -> impl Iterator<Item = char> {
    text.chars().filter(|c| !c.is_control())
}

/// Sets this style and no other.
fn sequence(style: Style) -> String {
    let mut sequence = "\x1b[0".to_string();
    if style.bold {
        sequence.push_str(";1");
    }
    if style.dim {
        sequence.push_str(";2");
    }
    for (color, normal, bright) in [(style.fg, 30, 90), (style.bg, 40, 100)] {
        let _ = match color {
            None => Ok(()),
            Some(Color::Theme { named, bright: false }) => {
                write!(sequence, ";{}", normal + named as u8)
            }
            Some(Color::Theme { named, bright: true }) => {
                write!(sequence, ";{}", bright + named as u8)
            }
            Some(Color::Rgb(red, green, blue)) => {
                write!(sequence, ";{};2;{red};{green};{blue}", normal + 8)
            }
        };
    }
    sequence.push('m');
    sequence
}

/// Where the terminal's cursor goes, as a row and a column from 1, or None when it is hidden or
/// its row is not on the screen.
fn placed(frame: &Frame, grid: Grid) -> Option<(usize, u16)> {
    let Cursor { row, at_byte } = frame.cursor.filter(|cursor| cursor.row < grid.rows.into())?;
    let mut before = String::new();
    let mut left = at_byte;
    for span in &frame.rows.get(row)?.row.spans {
        let text = span.text.get(..left).unwrap_or(&span.text);
        before.extend(printed(text));
        left -= text.len();
    }
    let cols = zeno_vt::clusters(&before).into_iter().map(|(_, width)| u16::from(width));
    let col = cols.fold(1, u16::saturating_add);
    Some((row + 1, col.min(grid.cols)))
}

/// What a pane that holds rows shows, and what of it is on the screen.
#[derive(Debug, Default)]
pub(crate) struct Drawing {
    frame: Frame,
    /// What went wrong with the code behind the rows, on the bottom row of the pane.
    notice: Option<String>,
    /// Each screen row as it was last sent. Empty when nothing is known to be on the screen.
    shown: Vec<String>,
    /// Where the cursor was last put, when it shows.
    cursor: Option<(usize, u16)>,
    begun: bool,
}

impl Drawing {
    pub(crate) fn set_frame(&mut self, frame: Frame) {
        self.frame = frame;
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
        let output = self.output(grid);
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

    /// The terminal output that puts the frame on the screen, which is empty when it is there.
    fn output(&mut self, grid: Grid) -> String {
        let height = usize::from(grid.rows);
        let blank = encoded(&FrameRow::default(), grid.cols);
        let rows = self.frame.rows.iter().take(height);
        let mut wanted: Vec<String> = rows.map(|row| encoded(row, grid.cols)).collect();
        wanted.resize(height, blank);
        if let (Some(notice), Some(bottom)) = (&self.notice, wanted.last_mut()) {
            *bottom = encoded(&Row::dim(notice.as_str()).into(), grid.cols);
        }
        let cursor = placed(&self.frame, grid);

        let mut output = String::new();
        for (index, row) in wanted.iter().enumerate() {
            if self.shown.get(index) != Some(row) {
                let _ = write!(output, "\x1b[{};1H{row}", index + 1);
            }
        }
        if output.is_empty() && cursor == self.cursor {
            return output;
        }
        let begin = if self.begun { "" } else { BEGIN };
        output.push_str("\x1b[0m");
        match cursor {
            Some((row, col)) => {
                let _ = write!(output, "\x1b[{row};{col}H\x1b[?25h");
            }
            None if self.cursor.is_some() => output.push_str("\x1b[?25l"),
            None => {}
        }
        self.begun = true;
        self.shown = wanted;
        self.cursor = cursor;
        format!("{}{begin}{output}{}", FRAME.0, FRAME.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: Grid = Grid { cols: 6, rows: 3, width_px: 0, height_px: 0 };

    fn framed<const N: usize>(rows: [Row; N]) -> Frame {
        Frame::from(Vec::from(rows))
    }

    fn shown(screen: &Screen) -> Vec<String> {
        screen.rows(screen.oldest_row(), u32::from(GRID.rows)).lines
    }

    #[test]
    fn only_the_rows_that_changed_are_sent() {
        let mut drawing = Drawing::default();
        drawing.set_frame(framed([Row::plain("one"), Row::plain("two")]));
        assert!(drawing.output(GRID).contains("one"));
        assert_eq!(drawing.output(GRID), "", "the same rows send nothing");

        drawing.set_frame(framed([Row::plain("one"), Row::plain("2")]));
        let frame = drawing.output(GRID);
        assert!(frame.contains("\x1b[2;1H") && !frame.contains("one"), "{frame:?}");
    }

    #[test]
    fn a_row_keeps_to_its_own_line_and_width() {
        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_frame(framed([
            Row::plain("a\r\n\x1b[2Jbcdefgh"),
            Row::plain("日本語字"),
            Row::plain("last"),
        ]));
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["a[2Jbc", "日本語", "last"]);
    }

    /// A terminal joins them whatever their styles, so what they take is measured joined too.
    #[test]
    fn a_character_split_between_two_spans_is_drawn_whole_in_the_first_ones_style() {
        let bold = Style { bold: true, ..Style::default() };
        let row = |first: &str, second: &str| Row {
            spans: vec![Span { style: bold, ..Span::plain(first) }, Span::plain(second)],
            ..Row::default()
        };
        let (encoded, cols) = cut(&row("e", "\u{301}f").spans, Style::default(), 6);
        assert_eq!((encoded.as_str(), cols), ("\x1b[0;1me\u{301}\x1b[0mf", 2));

        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_frame(framed([row("abcd\u{2764}", "\u{fe0f}x")]));
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen)[0], "abcd\u{2764}\u{fe0f}");
    }

    #[test]
    fn a_notice_takes_the_bottom_row_and_gives_it_back() {
        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_frame(framed([Row::plain("a"), Row::plain("b"), Row::plain("c")]));
        drawing.set_notice(Some("gone".into()));
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["a", "b", "gone"]);
        drawing.set_notice(None);
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["a", "b", "c"]);
    }

    #[test]
    fn a_row_keeps_its_right_side_and_is_highlighted_without_spaces() {
        let row = Row { right: vec![Span::plain("9")], ..Row::plain("abcdef") };
        let mut frame = framed([row.clone(), Row { spans: Vec::new(), ..row }]);
        frame.rows[0].selected = true;
        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_frame(frame);
        assert!(drawing.output(GRID).contains("\x1b[0;30;47m\x1b[2K\x1b[0;30;47mabcd\x1b[6G"));
        drawing.redraw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["abcd 9", "     9", ""]);
    }

    #[test]
    fn a_style_names_the_themes_colors_or_gives_its_own() {
        let style = |fg, bg| Style {
            fg: Color::parse(fg),
            bg: Color::parse(bg),
            bold: true,
            ..Style::default()
        };
        assert_eq!(sequence(style("red", "bright_cyan")), "\x1b[0;1;31;106m");
        assert_eq!(
            sequence(style("#0a0b0c", "#ffffff")),
            "\x1b[0;1;38;2;10;11;12;48;2;255;255;255m"
        );
    }

    #[test]
    fn the_cursor_is_where_text_goes_in() {
        let mut drawing = Drawing::default();
        let mut frame = framed([Row::plain("one"), Row::plain("\t日x")]);
        drawing.set_frame(frame.clone());
        assert!(!drawing.output(GRID).contains("\x1b[?25h"));
        frame.cursor = Some(Cursor { row: 1, at_byte: "\t日".len() });
        drawing.set_frame(frame.clone());
        assert_eq!(drawing.output(GRID), "\x1b[?2026h\x1b[0m\x1b[2;3H\x1b[?25h\x1b[?2026l");
        assert_eq!(drawing.output(GRID), "");
        frame.cursor = None;
        drawing.set_frame(frame);
        assert_eq!(drawing.output(GRID), "\x1b[?2026h\x1b[0m\x1b[?25l\x1b[?2026l");
    }
}
