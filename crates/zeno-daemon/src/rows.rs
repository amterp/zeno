//! Rows, and how they reach a terminal (`docs/pane-types.md`, section 5.2).
//!
//! A pane that holds rows is a list of them, and this turns one list into the terminal output
//! that puts it on the screen, sending only the rows that differ from those already there.

use std::fmt::Write as _;
use std::sync::Arc;

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_core::file_ref::FileRef;
use zeno_rows::{
    Color, Dropped, Frame, Laid, LaidRow, ListSource, NamedColor, Part, Placed, Row, Size, Span,
    Style, Under, wrapped,
};
use zeno_vt::Rgb;

use crate::list_find::Searched;
use crate::pane_screen::PaneScreen;
use crate::pty::Grid;
use crate::screen::Screen;

/// Before the first row: the alternate screen, which has no history for frames to fill, with
/// no wrapping, so a row cannot spill onto the next, and clusters measured as [`zeno_vt::clusters`]
/// measures them. The cursor is hidden until something takes text.
const BEGIN: &str = "\x1b[?1049h\x1b[?7l\x1b[?2027h\x1b[?25l";

/// Around a frame, so that a surface shows all of it at once (mode 2026).
const FRAME: (&str, &str) = ("\x1b[?2026h", "\x1b[?2026l");

/// The highlight of a list's selected item in a terminal nobody has given a theme, where the item's
/// spans have no color of their own. [`Screen::highlight`] is the background in any other.
const SELECTED: Style = Style {
    fg: Some(Color::Theme { named: NamedColor::Black, bright: false }),
    bg: Some(Color::Theme { named: NamedColor::White, bright: false }),
    bold: false,
    dim: false,
};

/// The longest link sent. libghostty ignores one of 2 KiB or more, and with it that the link before
/// it has ended.
const LINK_BYTES: usize = 2000;

/// A row as terminal output, from the daemon whose identity is `daemon`. `selected` is the style of
/// a highlighted one.
fn encoded(row: &LaidRow, daemon: &str, selected: Style) -> String {
    let base = if row.selected { selected } else { Style::default() };
    // Erased before it is written: erasing after a full row would take its last cell. It erases
    // in the color of the highlight, which reaches the edge without spaces for a copy to pick up.
    let mut encoded = format!("{}\x1b[2K", sequence(base));
    let row_link = url(row.link.as_deref(), row.file.as_ref(), daemon);
    let mut linked = None;
    let mut at = 0;
    for Placed { col, cols, span } in &row.spans {
        if *col != at {
            let _ = write!(encoded, "\x1b[{}G", col + 1);
        }
        let link = url(span.link.as_deref(), span.file.as_ref(), daemon).or(row_link.clone());
        if link != linked {
            let _ = write!(encoded, "\x1b]8;;{}\x1b\\", link.as_deref().unwrap_or_default());
            linked = link;
        }
        let Style { fg, bg, bold, dim } = span.style;
        let style = Style { fg: fg.or(base.fg), bg: bg.or(base.bg), bold, dim };
        encoded.push_str(&sequence(style));
        encoded.push_str(&span.text);
        at = col + cols;
    }
    if linked.is_some() {
        encoded.push_str("\x1b]8;;\x1b\\");
    }
    encoded
}

/// What a link in the terminal points at: `link`, or else `file`, which on the pane's own machine
/// names no host.
fn url(link: Option<&str>, file: Option<&FileRef>, daemon: &str) -> Option<String> {
    let url = match (link, file) {
        (Some(link), _) => percent_encoded(link, |byte| byte.is_ascii_graphic()),
        (None, Some(file)) => {
            let machine = if file.daemon == daemon { "" } else { file.machine.as_str() };
            let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte);
            format!(
                "file://{}{}",
                percent_encoded(machine, plain),
                percent_encoded(&file.path, plain)
            )
        }
        (None, None) => return None,
    };
    (url.len() <= LINK_BYTES).then_some(url)
}

fn percent_encoded(text: &str, stays: impl Fn(u8) -> bool) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if stays(byte) {
            encoded.push(byte.into());
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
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

/// What is said at the bottom of a pane that holds rows.
#[derive(Debug, Clone, Default)]
pub(crate) struct Notice {
    /// Its right part goes below the rest where one row is too narrow for both.
    pub(crate) said: Row,
    /// The command that prints all of it, for one too long for the pane.
    pub(crate) in_full: Option<String>,
}

/// The most rows that the text of a notice takes, which leaves the pane's own rows readable. It
/// never takes more than half of them either.
const MOST_NOTICE_ROWS: usize = 5;

/// The most of a notice's text that is kept, which is more than its rows have room for.
const MOST_NOTICE_BYTES: usize = 16 * 1024;

/// What a pane that holds rows shows, and what of it is on the screen.
#[derive(Debug, Default)]
pub(crate) struct Drawing {
    /// The identity of the daemon that runs the pane, whose files need no machine named.
    daemon: String,
    frame: Frame,
    /// What went wrong with the code behind the rows, at the bottom of the pane.
    notice: Option<Notice>,
    /// Each screen row as it was last sent. Empty when nothing is known to be on the screen.
    shown: Vec<String>,
    /// The row and the column where the cursor was last put, from 0, when it shows.
    cursor: Option<(u16, u16)>,
    /// The background of a selected item, in a terminal that has a theme.
    highlight: Option<Rgb>,
    /// Until the first draw the terminal may show the rows of an earlier daemon, which stay.
    begun: bool,
}

impl Drawing {
    pub(crate) fn of_daemon(daemon: String) -> Drawing {
        Drawing { daemon, ..Drawing::default() }
    }

    pub(crate) fn set_frame(&mut self, frame: Frame) {
        self.frame = frame;
    }

    pub(crate) fn set_notice(&mut self, mut notice: Option<Notice>) {
        for span in notice.iter_mut().flat_map(|notice| &mut notice.said.spans) {
            span.text.truncate(span.text.floor_char_boundary(MOST_NOTICE_BYTES));
        }
        self.notice = notice;
    }

    /// Whether something in the pane takes text.
    pub(crate) fn takes_text(&self) -> bool {
        self.frame.cursor.is_some()
    }

    /// The lists in the pane by their ids, from the top.
    pub(crate) fn lists(&self) -> Vec<(String, Arc<dyn ListSource>)> {
        let list =
            |part: &Part| Some((part.id.clone()?, Arc::clone(&part.listed.as_ref()?.source)));
        self.frame.parts.iter().filter_map(list).collect()
    }

    /// The list that find searches: the one called `focus`, or else the first.
    pub(crate) fn searched(&self, focus: Option<&str>) -> Option<Searched> {
        let mut lists = self.frame.parts.iter().filter(|part| part.listed.is_some());
        let part = lists.clone().find(|part| part.id.as_deref() == focus).or(lists.next())?;
        let source = &part.listed.as_ref()?.source;
        let at = part.rows.iter().find(|row| row.selected).or(part.rows.first());
        Some(Searched {
            list: part.id.clone()?,
            source: Arc::downgrade(source),
            filter: source.shown().asked.filter.clone(),
            at: at.and_then(|row| row.item.clone()),
        })
    }

    /// What of the pieces is at a cell, counted from 0. Nothing is under a notice.
    pub(crate) fn under(&self, cell: (u16, u16), grid: Grid) -> Option<Under> {
        if self.is_on_notice(cell.0, grid.into()) {
            return None;
        }
        self.frame.under(cell, grid.into(), zeno_vt::clusters)
    }

    /// `files` dropped at a cell, and what is there. None when its item has left the list since it
    /// was drawn.
    pub(crate) fn dropped(
        &self,
        files: Vec<FileRef>,
        at: Option<(u16, u16)>,
        grid: Grid,
    ) -> Option<Dropped> {
        self.frame.dropped(files, at.and_then(|cell| self.under(cell, grid)))
    }

    /// The file that the whole of a row stands for, counted from 0.
    pub(crate) fn file_of(&self, row: u16, grid: Grid) -> Option<FileRef> {
        if self.is_on_notice(row, grid.into()) {
            return None;
        }
        let laid = self.frame.laid_out(grid.into(), zeno_vt::clusters);
        laid.rows.into_iter().nth(row.into())?.file
    }

    fn is_on_notice(&self, row: u16, size: Size) -> bool {
        usize::from(row) + self.notice_laid(size).len() >= size.rows.into()
    }

    fn notice_laid(&self, size: Size) -> Vec<LaidRow> {
        let Some(Notice { said, in_full }) = &self.notice else { return Vec::new() };
        let cells = |spans: &[Span]| {
            let text: String = spans.iter().map(|span| span.text.as_str()).collect();
            zeno_vt::clusters(&text).iter().map(|(_, cells)| usize::from(*cells)).sum::<usize>()
        };
        let one_row = |row: Row| {
            let size = Size { rows: size.rows.min(1), ..size };
            Frame::from(vec![row]).laid_out(size, zeno_vt::clusters).rows
        };
        let beside = if said.right.is_empty() { 0 } else { 1 + cells(&said.right) };
        if size.rows < 2 || cells(&said.spans) + beside <= size.cols.into() {
            return one_row(said.clone());
        }
        let text = Row { spans: said.spans.clone(), ..Row::default() };
        let most = usize::from(size.rows / 2).clamp(1, MOST_NOTICE_ROWS);
        let mut rows = wrapped(&text, size.cols, most + 1, zeno_vt::clusters);
        if rows.len() > most {
            rows.truncate(most);
            let last = rows.pop().unwrap_or_default();
            rows.extend(one_row(match in_full.as_ref().filter(|_| most > 1) {
                Some(command) => Row::dim(format!("… in full: {command}")),
                None => Row {
                    spans: last.spans.into_iter().map(|placed| placed.span).collect(),
                    right: Row::dim("…").spans,
                    ..Row::default()
                },
            }));
        }
        if !said.right.is_empty() {
            rows.extend(one_row(Row { spans: said.right.clone(), ..Row::default() }));
        }
        rows
    }

    /// Sends the rows that differ from those on the screen.
    pub(crate) fn draw(&mut self, pane: &PaneScreen) {
        let mut screen = pane.screen();
        self.draw_locked(&mut screen, pane.grid());
    }

    /// Sends the rows whose colors come from the theme, once the terminal has another one.
    pub(crate) fn theme_changed(&mut self, pane: &PaneScreen) {
        if self.begun {
            self.draw(pane);
        }
    }

    /// Lays the rows out again at a size the terminal has just taken, whatever it then shows.
    pub(crate) fn redraw_locked(&mut self, screen: &mut Screen, grid: Grid) {
        if self.begun {
            self.shown.clear();
            self.draw_locked(screen, grid);
        }
    }

    fn draw_locked(&mut self, screen: &mut Screen, grid: Grid) {
        self.highlight = screen.highlight();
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

    /// The style of a selected item's rows.
    fn selected(&self) -> Style {
        self.highlight.map_or(SELECTED, |Rgb { r, g, b }| Style {
            bg: Some(Color::Rgb(r, g, b)),
            ..Style::default()
        })
    }

    /// The terminal output that puts the frame on the screen, which is empty when it is there.
    fn output(&mut self, grid: Grid) -> String {
        let size = Size::from(grid);
        let Laid { mut rows, mut cursor } = self.frame.laid_out(size, zeno_vt::clusters);
        let notice = self.notice_laid(size);
        let above = rows.len() - notice.len();
        rows.splice(above.., notice);
        cursor = cursor.filter(|(row, _)| usize::from(*row) < above);
        let selected = self.selected();
        let wanted: Vec<String> =
            rows.iter().map(|row| encoded(row, &self.daemon, selected)).collect();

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
                let _ = write!(output, "\x1b[{};{}H\x1b[?25h", row + 1, col + 1);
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
    use zeno_rows::Cursor;

    use super::*;

    const GRID: Grid = Grid { cols: 6, rows: 3, width_px: 0, height_px: 0 };

    fn framed<const N: usize>(rows: [Row; N]) -> Frame {
        Frame::from(Vec::from(rows))
    }

    fn saying(said: Row) -> Notice {
        Notice { said, in_full: None }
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

    /// It is laid out again with each draw, while the screen is held.
    #[test]
    fn of_a_very_long_error_only_what_may_show_is_kept() {
        let mut drawing = Drawing::default();
        drawing.set_notice(Some(saying(Row::plain("é".repeat(1 << 20)))));
        let kept = drawing.notice.as_ref().unwrap().said.spans[0].text.capacity();
        assert!(kept <= 16 * 1024, "{kept} bytes");
        let size = Size { cols: 20, rows: 10 };
        assert_eq!(drawing.notice_laid(size).len(), 5);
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
        let mut drawing = Drawing::default();
        drawing.set_frame(framed([row("e", "\u{301}f")]));
        let output = drawing.output(GRID);
        assert!(output.contains("\x1b[0;1me\u{301}\x1b[0mf"), "{output:?}");

        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_frame(framed([row("abcd\u{2764}", "\u{fe0f}x")]));
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen)[0], "abcd\u{2764}\u{fe0f}");
    }

    #[test]
    fn a_new_size_leaves_the_rows_of_an_earlier_daemon_until_there_are_newer_ones() {
        let mut screen = Screen::for_tests(GRID);
        assert!(screen.output(b"kept").is_empty());
        let mut drawing = Drawing::default();
        drawing.redraw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen)[0], "kept");
        drawing.set_frame(framed([Row::plain("new")]));
        drawing.draw_locked(&mut screen, GRID);
        drawing.redraw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen)[0], "new");
    }

    #[test]
    fn a_notice_takes_the_bottom_row_and_gives_it_back() {
        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_frame(framed([Row::plain("a"), Row::plain("b"), Row::plain("c")]));
        drawing.set_notice(Some(saying(Row::dim("gone"))));
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["a", "b", "gone"]);
        drawing.set_notice(None);
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["a", "b", "c"]);
    }

    #[test]
    fn a_notice_too_wide_for_one_row_has_its_right_part_below() {
        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_frame(framed([Row::plain("a"), Row::plain("b"), Row::plain("c")]));
        let notice = |text| Some(saying(Row { right: Row::dim("r").spans, ..Row::dim(text) }));
        drawing.set_notice(notice("gone"));
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["a", "b", "gone r"]);
        drawing.set_notice(notice("broken"));
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["a", "broken", "r"]);
        assert!(drawing.is_on_notice(1, GRID.into()) && !drawing.is_on_notice(0, GRID.into()));
    }

    #[test]
    fn a_long_notice_goes_on_below() {
        let grid = Grid { cols: 20, rows: 10, ..GRID };
        let mut screen = Screen::for_tests(grid);
        let mut drawing = Drawing::default();
        let right = Row::dim("Enter restarts").spans;
        let why = "a part of a row is a list of parts itself: it has one level";
        drawing.set_notice(Some(saying(Row { right: right.clone(), ..Row::plain(why) })));
        drawing.draw_locked(&mut screen, grid);
        let lines = |screen: &Screen| screen.rows(screen.oldest_row(), grid.rows.into()).lines;
        let rows = lines(&screen);
        let said = ["a part of a row is a", " list of parts itsel", "f: it has one level"];
        assert_eq!(rows[6..9], said);
        assert_eq!(rows[9], "Enter restarts");

        let said = Row { right, ..Row::plain("abcdefghij".repeat(20)) };
        let in_full = Some("logs desk".to_string());
        drawing.set_notice(Some(Notice { said: said.clone(), in_full }));
        drawing.draw_locked(&mut screen, grid);
        let rows = lines(&screen);
        let whole = "abcdefghijabcdefghij";
        assert_eq!(
            rows[4..],
            [whole, whole, whole, whole, "… in full: logs desk", "Enter restarts"]
        );
        drawing.set_notice(Some(saying(said)));
        drawing.draw_locked(&mut screen, grid);
        assert_eq!(lines(&screen)[8], "abcdefghijabcdefgh …");
    }

    #[test]
    fn a_row_keeps_its_right_side_and_is_highlighted_without_spaces() {
        let row = Row { right: vec![Span::plain("9")], ..Row::plain("abcdef") };
        let mut frame = framed([row.clone(), Row { spans: Vec::new(), ..row }]);
        frame.parts[0].rows[0].selected = true;
        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        drawing.set_frame(frame);
        assert!(drawing.output(GRID).contains("\x1b[0;30;47m\x1b[2K\x1b[0;30;47mabcd\x1b[6G"));
        drawing.redraw_locked(&mut screen, GRID);
        assert_eq!(shown(&screen), ["abcd 9", "     9", ""]);
    }

    #[test]
    fn a_theme_gives_the_highlight_its_background_and_leaves_the_text_its_color() {
        let mut screen = Screen::for_tests(GRID);
        let mut drawing = Drawing::default();
        let row = LaidRow { selected: true, ..LaidRow::default() };
        drawing.highlight = screen.highlight();
        assert_eq!(drawing.highlight, None, "no app has said which theme it has");
        assert_eq!(encoded(&row, "", drawing.selected()), "\x1b[0;30;47m\x1b[2K");

        screen.set_theme_for_tests(0xc0_ca_f5, 0x1a_1b_26);
        drawing.draw_locked(&mut screen, GRID);
        assert_eq!(encoded(&row, "", drawing.selected()), "\x1b[0;48;2;53;55;71m\x1b[2K");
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
    fn a_row_links_to_what_it_stands_for_and_a_span_to_its_own() {
        let file = |daemon: &str, path: &str| FileRef {
            daemon: daemon.into(),
            machine: "dev box".into(),
            path: path.into(),
            ..FileRef::default()
        };
        let span = Span { link: Some("https://x.dev/é\x07".into()), ..Span::plain("b") };
        let row = Row {
            spans: vec![Span::plain("a"), span, Span::plain("c")],
            file: Some(file("own", "/a b/#1")),
            ..Row::default()
        };
        let mut drawing = Drawing::of_daemon("own".into());
        drawing.set_frame(framed([row.clone()]));
        let output = drawing.output(GRID);
        let row_link = "\x1b]8;;file:///a%20b/%231\x1b\\";
        assert!(
            output.contains(&format!(
                "{row_link}\x1b[0ma\x1b]8;;https://x.dev/%C3%A9%07\x1b\\\x1b[0mb{row_link}\x1b[0mc\
                 \x1b]8;;\x1b\\"
            )),
            "{output:?}"
        );
        assert_eq!(drawing.file_of(0, GRID), row.file);
        assert_eq!(drawing.file_of(1, GRID), None);

        let far = Row { file: Some(file("other", "/x")), ..Row::plain("far") };
        let long = Row { link: Some("x".repeat(LINK_BYTES + 1)), ..Row::plain("long") };
        drawing.set_frame(framed([far, long]));
        let output = drawing.output(GRID);
        assert!(output.contains("\x1b]8;;file://dev%20box/x\x1b\\"), "{output:?}");
        assert!(!output.contains("xxx"), "{output:?}");
    }

    #[test]
    fn the_cursor_is_where_text_goes_in() {
        let mut drawing = Drawing::default();
        let mut frame = framed([Row::plain("one"), Row::plain("\t日x")]);
        drawing.set_frame(frame.clone());
        assert!(!drawing.output(GRID).contains("\x1b[?25h"));
        let at_byte = "日".len();
        frame.cursor = Some(Cursor { part: 1, in_filter: false, at_byte, prompt_bytes: 0 });
        drawing.set_frame(frame.clone());
        assert_eq!(drawing.output(GRID), "\x1b[?2026h\x1b[0m\x1b[2;3H\x1b[?25h\x1b[?2026l");
        assert_eq!(drawing.output(GRID), "");
        frame.cursor = None;
        drawing.set_frame(frame);
        assert_eq!(drawing.output(GRID), "\x1b[?2026h\x1b[0m\x1b[?25l\x1b[?2026l");
    }
}
