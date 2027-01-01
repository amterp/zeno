//! Fitting a [`Frame`] to a pane: which rows show, and which cells each part of their text is in.

use std::ops::Range;

use zeno_core::file_ref::FileRef;

use crate::frame::{Cursor, Frame, FrameRow, Listed, Part, Size, shared_out};
use crate::piece::{Align, Column, Cut};
use crate::row::{Row, Span};
use crate::source::Key;

/// Splits text into the clusters that a terminal draws as one, each with the cells it takes: none,
/// one or two. The terminal that shows the rows says so, since two answers would put the cursor
/// and the columns out of place.
pub type Clusters = fn(&str) -> Vec<(&str, u8)>;

/// [`Clusters`] where no terminal is at hand: a cell for each character.
pub fn one_cell_each(text: &str) -> Vec<(&str, u8)> {
    text.char_indices().map(|(at, c)| (&text[at..at + c.len_utf8()], 1)).collect()
}

/// A pane's rows, exactly as many as it has.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Laid {
    pub rows: Vec<LaidRow>,
    /// The row and the column of the cursor, from 0, when it shows.
    pub cursor: Option<(u16, u16)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaidRow {
    /// From left to right. Cells between them are blank.
    pub spans: Vec<Placed>,
    pub selected: bool,
    /// Which of the frame's parts it belongs to. None below the last.
    pub part: Option<usize>,
    pub item: Option<Key>,
    /// What the whole row stands for, where a span says nothing else.
    pub file: Option<FileRef>,
    pub link: Option<String>,
}

/// Text of one style, without control characters, so text from anywhere stays on its row.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    /// The first cell it is in, from 0.
    pub col: u16,
    /// How many it takes.
    pub cols: u16,
    pub span: Span,
}

impl LaidRow {
    /// What a person reads in it, with a space for each blank cell between two spans.
    pub fn text(&self) -> String {
        let mut text = String::new();
        let mut at = 0;
        for placed in &self.spans {
            text.extend(std::iter::repeat_n(' ', placed.col.saturating_sub(at).into()));
            text.push_str(&placed.span.text);
            at = placed.col + placed.cols;
        }
        text
    }
}

/// What is at a cell of a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Under {
    /// The id of the piece.
    pub piece: String,
    /// The item, in a list.
    pub item: Option<Key>,
    /// Where in the text of an input, in bytes.
    pub at_byte: Option<usize>,
}

impl Frame {
    pub fn laid_out(&self, size: Size, clusters: Clusters) -> Laid {
        let heights = shared_out(self.parts.iter().map(|part| part.height), size.rows);
        let mut laid = Laid::default();
        for (index, (part, height)) in self.parts.iter().zip(heights).enumerate() {
            let cursor = self.cursor.filter(|cursor| cursor.part == index);
            let from = laid.rows.len();
            let filters = usize::from(part.filter.is_some()).min(height);
            let mut said = said_below(part.said.as_ref(), height - filters, size.cols, clusters);
            let mut place = |row: &Row, cursor: Option<Cursor>, at: usize| {
                let Some(cursor) = cursor else { return line(row, size.cols, clusters) };
                let (line, col) = line_with_cursor(row, cursor, size.cols, clusters);
                laid.cursor = u16::try_from(at).ok().map(|at| (at, col));
                line
            };
            let body = height - filters - said.len();
            let mut rows = match (&part.listed, part.rows.first()) {
                (Some(listed), _) => list(part, listed, body, size.cols, clusters),
                (None, Some(first)) if body > 0 => {
                    let line = place(&first.row, cursor.filter(|cursor| !cursor.in_filter), from);
                    vec![LaidRow { selected: first.selected, ..line }]
                }
                (None, _) => Vec::new(),
            };
            rows.resize(body, LaidRow::default());
            rows.append(&mut said);
            for filter in part.filter.iter().take(filters) {
                let cursor = cursor.filter(|cursor| cursor.in_filter);
                let row = place(filter, cursor, from + rows.len());
                rows.push(row);
            }
            for row in &mut rows {
                row.part = Some(index);
            }
            laid.rows.append(&mut rows);
        }
        laid.rows.resize(size.rows.into(), LaidRow::default());
        laid
    }

    /// What is at a cell, counted from 0, of the pane as [`Frame::laid_out`] shows it.
    pub fn under(&self, (row, col): (u16, u16), size: Size, clusters: Clusters) -> Option<Under> {
        let laid = self.laid_out(size, clusters);
        let row_here = laid.rows.get(usize::from(row))?;
        let part = self.parts.get(row_here.part?)?;
        let piece = part.id.clone()?;
        let input = part.rows.first().filter(|_| part.listed.is_none());
        let at_byte = input.map(|input| {
            let before = self.cursor.filter(|_| laid.cursor.is_some_and(|(at, _)| at == row));
            let line = Line::new(&input.row.spans, clusters);
            let hidden = before.map_or(0, |cursor| line.hidden_at(col, cursor, size.cols));
            line.byte_at(col.saturating_add(hidden))
        });
        Some(Under { piece, item: row_here.item.clone(), at_byte })
    }
}

/// What a list says below its items, in a part of `height` rows without the one of its filter.
pub(crate) fn said_below(
    said: Option<&Row>,
    height: usize,
    cols: u16,
    clusters: Clusters,
) -> Vec<LaidRow> {
    let most = (height / 2).max(1).min(height);
    said.map_or_else(Vec::new, |said| wrapped(said, cols, most, clusters))
}

/// The rows of a list that show in `height`: from its first, or from as far down as it takes for
/// the selected item to be whole.
fn list(
    part: &Part,
    listed: &Listed,
    height: usize,
    cols: u16,
    clusters: Clusters,
) -> Vec<LaidRow> {
    let from = first_shown(&part.rows, listed.wrap, height, cols, clusters);
    let mut laid: Vec<LaidRow> = Vec::with_capacity(height);
    for row in &part.rows[from..] {
        if laid.len() >= height {
            break;
        }
        // One that is of no item is what the list says, which is shown whole.
        let rows = if listed.wrap || row.item.is_none() {
            wrapped(&row.row, cols, height - laid.len(), clusters)
        } else if listed.columns.is_empty() {
            vec![line(&row.row, cols, clusters)]
        } else {
            vec![in_columns(&row.row, &listed.columns, cols, clusters)]
        };
        laid.extend(rows.into_iter().map(|laid| LaidRow {
            selected: row.selected,
            item: row.item.clone(),
            ..laid
        }));
    }
    laid
}

/// The first of `rows` to show for the selected one to fit in `height` with all that is above it.
fn first_shown(
    rows: &[FrameRow],
    wrap: bool,
    height: usize,
    cols: u16,
    clusters: Clusters,
) -> usize {
    let Some(selected) = rows.iter().position(|row| row.selected) else { return 0 };
    if !wrap {
        return (selected + 1).saturating_sub(height).min(selected);
    }
    selected - fitting(rows[..selected].iter().rev(), &rows[selected], height, cols, clusters)
}

/// How many of the rows `others`, each wrapped, fit in `height` next to `first`, which shows
/// whether or not it fits.
pub(crate) fn fitting<'a>(
    others: impl Iterator<Item = &'a FrameRow>,
    first: &FrameRow,
    height: usize,
    cols: u16,
    clusters: Clusters,
) -> usize {
    // One more than there is room for says that it does not fit.
    let takes = |row: &FrameRow| wrapped(&row.row, cols, height + 1, clusters).len();
    let mut left = height.saturating_sub(takes(first));
    let fits = others.take_while(|row| {
        let after = left.checked_sub(takes(row));
        left = after.unwrap_or(0);
        after.is_some()
    });
    fits.count()
}

/// The text of some spans, by the clusters it is drawn in.
struct Line<'a> {
    spans: &'a [Span],
    text: String,
    cells: Vec<Cell>,
}

/// One cluster: its bytes in the text, the cells it takes and the span it begins in.
struct Cell {
    bytes: Range<usize>,
    cols: u16,
    span: usize,
}

/// The bytes that the text in one cell has at most, as a first guess. An emoji of a whole family
/// has 25.
const CELL_BYTES: usize = 64;

impl Line<'_> {
    fn new(spans: &[Span], clusters: Clusters) -> Line<'_> {
        Line::beginning(spans, usize::MAX, clusters)
    }

    /// As much of the text as it takes to fill `cells`, and a little more. Cutting a text into
    /// clusters costs far more than reading it.
    fn beginning(spans: &[Span], cells: usize, clusters: Clusters) -> Line<'_> {
        let mut most_bytes = cells.saturating_add(2).saturating_mul(CELL_BYTES);
        loop {
            let line = Line::of_bytes(spans, most_bytes, clusters);
            // The last cluster may go on after the cut.
            let whole = &line.cells[..line.cells.len().saturating_sub(1)];
            let filled: usize = whole.iter().map(|cell| usize::from(cell.cols)).sum();
            if line.text.len() < most_bytes || filled >= cells {
                return line;
            }
            most_bytes = most_bytes.saturating_mul(4);
        }
    }

    fn of_bytes(spans: &[Span], most_bytes: usize, clusters: Clusters) -> Line<'_> {
        let mut text = String::new();
        let mut ends = Vec::with_capacity(spans.len());
        for span in spans {
            for letter in printed(&span.text) {
                if text.len() >= most_bytes {
                    break;
                }
                text.push(letter);
            }
            ends.push(text.len());
        }
        let (mut at, mut span) = (0, 0);
        // All of it at once, since a cluster can go on into the next span.
        let cells = clusters(&text).into_iter().map(|(cluster, cols)| {
            while ends.get(span).is_some_and(|end| *end <= at) {
                span += 1;
            }
            let bytes = at..at + cluster.len();
            at = bytes.end;
            Cell { bytes, cols: cols.into(), span }
        });
        let cells = cells.collect();
        Line { spans, text, cells }
    }

    fn cols(&self, cells: Range<usize>) -> u16 {
        self.cells[cells].iter().fold(0, |sum: u16, cell| sum.saturating_add(cell.cols))
    }

    /// Where to stop for the cells from `from` on to take at most `cols`.
    fn end(&self, from: usize, cols: u16) -> usize {
        let mut left = cols;
        let fitting = self.cells[from..].iter().take_while(|cell| {
            // A cluster of no width would join the last cell of a full row.
            let fits = left > 0 && cell.cols <= left;
            left = left.saturating_sub(cell.cols);
            fits
        });
        from + fitting.count()
    }

    /// Where to begin for the cells before `to` to take at most `cols`.
    fn start(&self, to: usize, cols: u16) -> usize {
        let mut left = cols;
        let fitting = self.cells[..to].iter().rev().take_while(|cell| {
            let fits = cell.cols <= left;
            left = left.saturating_sub(cell.cols);
            fits
        });
        to - fitting.count()
    }

    /// Puts these cells from `col` on, and says where they end.
    fn place(&self, cells: Range<usize>, mut col: u16, placed: &mut Vec<Placed>) -> u16 {
        for run in self.cells[cells].chunk_by(|a, b| a.span == b.span) {
            let (first, last) = (&run[0], &run[run.len() - 1]);
            let cols = run.iter().fold(0, |sum: u16, cell| sum.saturating_add(cell.cols));
            let text = self.text[first.bytes.start..last.bytes.end].to_string();
            placed.push(Placed { col, cols, span: self.spans[first.span].with_text(text) });
            col = col.saturating_add(cols);
        }
        col
    }

    /// The cell that begins at a byte of the text.
    fn cell_at(&self, byte: usize) -> usize {
        self.cells.partition_point(|cell| cell.bytes.start < byte)
    }

    /// The byte that the cluster in a column begins at, or the end of the text.
    fn byte_at(&self, col: u16) -> usize {
        self.cells.get(self.end(0, col)).map_or(self.text.len(), |cell| cell.bytes.start)
    }

    /// The first cell after the prompt that shows, for the cursor to show too, and the columns
    /// that are hidden.
    fn scrolled(&self, cursor: Cursor, cols: u16) -> (usize, u16) {
        let (prompt, at) = (self.cell_at(cursor.prompt_bytes), self.cell_at(cursor.at_byte));
        // One more for the cursor itself.
        let room = cols.saturating_sub(self.cols(0..prompt)).saturating_sub(1);
        let from = self.start(at, room).max(prompt);
        (from, self.cols(prompt..from))
    }

    /// The columns that are hidden to the left of `col`, which are none in the prompt.
    fn hidden_at(&self, col: u16, cursor: Cursor, cols: u16) -> u16 {
        let prompt = self.cols(0..self.cell_at(cursor.prompt_bytes));
        if col < prompt { 0 } else { self.scrolled(cursor, cols).1 }
    }
}

/// How long the text of some spans is once it is laid out.
pub(crate) fn printed_bytes(spans: &[Span]) -> usize {
    spans.iter().flat_map(|span| printed(&span.text)).map(char::len_utf8).sum()
}

fn printed(text: &str) -> impl Iterator<Item = char> {
    text.chars().filter(|c| !c.is_control())
}

fn of(row: &Row, spans: Vec<Placed>) -> LaidRow {
    LaidRow { spans, file: row.file.clone(), link: row.link.clone(), ..LaidRow::default() }
}

/// Puts the part of `row` that keeps to the right edge, and says how many cells are left of it.
fn placed_right(row: &Row, cols: u16, clusters: Clusters, placed: &mut Vec<Placed>) -> u16 {
    let line = Line::beginning(&row.right, cols.into(), clusters);
    let cells = 0..line.end(0, cols);
    let takes = line.cols(cells.clone());
    line.place(cells, cols - takes, placed);
    cols.saturating_sub(takes + u16::from(takes > 0))
}

/// Puts the part of `row` that keeps to the left edge, and says where the text after it begins. It
/// leaves that two cells, which the widest cluster takes.
fn placed_left(row: &Row, room: u16, clusters: Clusters, placed: &mut Vec<Placed>) -> u16 {
    let line = Line::beginning(&row.left, room.into(), clusters);
    line.place(0..line.end(0, room.saturating_sub(2)), 0, placed)
}

/// Puts a line in these cells, without what there is no room for.
fn place_cut(line: &Line<'_>, cut: Cut, room: Range<u16>, placed: &mut Vec<Placed>) {
    let all = line.cells.len();
    let Some(kept) = (room.end - room.start).checked_sub(1) else { return };
    let more = |col, next_to: usize| {
        let span = &line.spans[line.cells[next_to.min(all - 1)].span];
        Placed { col, cols: 1, span: span.with_text("…".into()) }
    };
    if line.cols(0..all) <= kept + 1 {
        line.place(0..all, room.start, placed);
        return;
    }
    match cut {
        Cut::End => {
            let to = line.end(0, kept);
            let after = line.place(0..to, room.start, placed);
            placed.push(more(after, to));
        }
        Cut::Start => {
            let from = line.start(all, kept);
            placed.push(more(room.start, from));
            line.place(from..all, room.start + 1, placed);
        }
    }
}

fn line(row: &Row, cols: u16, clusters: Clusters) -> LaidRow {
    let (mut placed, mut right) = (Vec::new(), Vec::new());
    let room = placed_right(row, cols, clusters, &mut right);
    let from = placed_left(row, room, clusters, &mut placed);
    match row.cut {
        Cut::End => {
            let line = Line::beginning(&row.spans, room.into(), clusters);
            line.place(0..line.end(0, room - from), from, &mut placed);
        }
        Cut::Start => {
            let line = Line::new(&row.spans, clusters);
            place_cut(&line, Cut::Start, from..room, &mut placed);
        }
    }
    placed.append(&mut right);
    of(row, placed)
}

/// A row with the cursor in it, scrolled so far that it shows, and the cursor's column.
fn line_with_cursor(row: &Row, cursor: Cursor, cols: u16, clusters: Clusters) -> (LaidRow, u16) {
    let line = Line::new(&row.spans, clusters);
    let (from, _) = line.scrolled(cursor, cols);
    let prompt = line.cell_at(cursor.prompt_bytes);
    let mut placed = Vec::new();
    let after = line.place(0..line.end(0, cols).min(prompt), 0, &mut placed);
    let cell = line.cell_at(cursor.at_byte);
    let col = after.saturating_add(line.cols(from..cell.max(from)));
    line.place(from..line.end(from, cols.saturating_sub(after)), after, &mut placed);
    (of(row, placed), col.min(cols.saturating_sub(1)))
}

/// A row on as many rows as it needs and at most `most`, each beginning after its left part. That
/// and its right part are on the first.
pub fn wrapped(row: &Row, cols: u16, most: usize, clusters: Clusters) -> Vec<LaidRow> {
    if most == 0 {
        return Vec::new();
    }
    let (mut placed, mut right) = (Vec::new(), Vec::new());
    let first = placed_right(row, cols, clusters, &mut right);
    let begin = placed_left(row, first, clusters, &mut placed);
    let mut room = first - begin;
    let line = Line::beginning(&row.spans, most.saturating_mul(cols.into()), clusters);
    let mut rows = Vec::new();
    let mut from = 0;
    loop {
        // At least one, for a pane narrower than what it shows.
        let to = line.end(from, room).max(from + usize::from(room > 0));
        let to = to.min(line.cells.len());
        line.place(from..to, begin, &mut placed);
        placed.append(&mut right);
        rows.push(of(row, std::mem::take(&mut placed)));
        if to >= line.cells.len() || rows.len() == most || (to == from && rows.len() > 1) {
            return rows;
        }
        (from, room) = (to, cols - begin);
    }
}

/// A row with one span to a column.
fn in_columns(row: &Row, columns: &[Column], cols: u16, clusters: Clusters) -> LaidRow {
    let (mut placed, mut right) = (Vec::new(), Vec::new());
    let left = placed_right(row, cols, clusters, &mut right);
    let begin = placed_left(row, left, clusters, &mut placed);
    for (index, room) in widths(columns, left - begin) {
        let (column, Some(span)) = (&columns[index], row.spans.get(index)) else { continue };
        let line = Line::new(std::slice::from_ref(span), clusters);
        let blank = match column.align {
            Align::Left => 0,
            Align::Right => (room.end - room.start).saturating_sub(line.cols(0..line.cells.len())),
        };
        let room = begin + room.start + blank..begin + room.end;
        place_cut(&line, column.cut, room, &mut placed);
    }
    placed.append(&mut right);
    of(row, placed)
}

/// The cells of each column that shows, with a blank one between two. While one that shares what
/// is left would get less than its `min`, the next of those with `drop` goes.
fn widths(columns: &[Column], cols: u16) -> Vec<(usize, Range<u16>)> {
    let mut shown: Vec<usize> = (0..columns.len()).collect();
    loop {
        let sharing = || shown.iter().filter(|index| columns[**index].width.is_none());
        let sharers = u16::try_from(sharing().count()).unwrap_or(u16::MAX);
        let gaps = u16::try_from(shown.len().saturating_sub(1)).unwrap_or(u16::MAX);
        let fixed = shown.iter().filter_map(|index| columns[*index].width);
        let fixed = fixed.fold(gaps, u16::saturating_add);
        let left = cols.checked_sub(fixed);
        let share = left.unwrap_or(0).checked_div(sharers).unwrap_or(0);
        let fits = left.is_some() && sharing().all(|index| share >= columns[*index].min.max(1));
        let next = shown.iter().copied().filter(|index| columns[*index].drop.is_some());
        if let Some(next) = next.min_by_key(|index| columns[*index].drop)
            && !fits
        {
            shown.retain(|index| *index != next);
            continue;
        }
        let mut over = left.unwrap_or(0).checked_rem(sharers).unwrap_or(0);
        let mut at = 0;
        let placed = shown.iter().map(|index| {
            let width = columns[*index].width.unwrap_or_else(|| {
                let more = u16::from(over > 0);
                over -= more;
                share + more
            });
            let cells = at.min(cols)..at.saturating_add(width).min(cols);
            at = cells.end.saturating_add(1);
            (*index, cells)
        });
        return placed.collect();
    }
}

#[cfg(test)]
mod tests;
