use std::sync::Arc;

use super::*;
use crate::frame::Height;
use crate::memory::{ListOf, MemoryList, Room};

const fn size(cols: u16, rows: u16) -> Size {
    Size { cols, rows }
}

fn texts(laid: &Laid) -> Vec<String> {
    laid.rows.iter().map(LaidRow::text).collect()
}

/// A list with a row for each text, of which `selected` is the selected one's position.
fn listing(rows: &[&str], selected: usize, wrap: bool) -> Part {
    let rows = rows.iter().enumerate().map(|(index, text)| FrameRow {
        row: Row::plain(*text),
        selected: index == selected,
        item: Some(Key::Text((*text).to_string())),
    });
    let source = Arc::new(MemoryList::new(ListOf::default(), Room::default()));
    Part {
        id: Some("list".into()),
        height: Height::Share,
        rows: rows.collect(),
        listed: Some(Listed { source, wrap, columns: Arc::default() }),
        said: None,
        filter: None,
    }
}

fn frame(parts: Vec<Part>) -> Frame {
    Frame { parts, cursor: None }
}

#[test]
fn a_smaller_pane_keeps_the_line_below_a_list_and_the_selected_item() {
    let list = listing(&["one", "two", "three", "four"], 2, false);
    let frame = frame(vec![list, Row::plain("status").into()]);
    let at = |rows| texts(&frame.laid_out(size(10, rows), one_cell_each));
    assert_eq!(at(6), ["one", "two", "three", "four", "", "status"]);
    assert_eq!(at(3), ["two", "three", "status"]);
    assert_eq!(at(1), ["status"]);
    let laid = frame.laid_out(size(10, 6), one_cell_each);
    assert_eq!(laid.rows.iter().position(|row| row.selected), Some(2));
    assert_eq!((laid.rows[4].part, laid.rows[5].part), (Some(0), Some(1)));
}

#[test]
fn the_part_on_the_right_keeps_to_the_edge_and_cuts_the_left() {
    let row = |text| Row { right: vec![Span::plain("12")], ..Row::plain(text) };
    let at = |text| line(&row(text), 8, one_cell_each).text();
    assert_eq!(at("ab"), "ab    12");
    assert_eq!(at("abcdefgh"), "abcde 12");
}

#[test]
fn the_part_on_the_left_stays_and_leaves_room_for_the_text() {
    let row = Row { left: vec![Span::plain(" 12 ")], ..Row::plain("abcdefgh") };
    let at = |cols| wrapped(&row, cols, 99, one_cell_each).iter().map(LaidRow::text).collect();
    let at: [Vec<String>; 3] = [12, 7, 3].map(at);
    assert_eq!(
        at,
        [
            vec![" 12 abcdefgh"],
            vec![" 12 abc", "    def", "    gh"],
            vec![" ab", " cd", " ef", " gh"],
        ]
    );
    let columns = [Column { min: 1, ..Column::default() }, Column::default()];
    let row = Row { spans: vec![Span::plain("one"), Span::plain("two")], ..row };
    assert_eq!(in_columns(&row, &columns, 12, one_cell_each).text(), " 12 one  two");
}

#[test]
fn a_row_loses_its_beginning_when_it_says_so() {
    let row = |text| Row { cut: Cut::Start, ..Row::plain(text) };
    let at = |text, cols| line(&row(text), cols, one_cell_each).text();
    assert_eq!(at("src/main.rs", 11), "src/main.rs");
    assert_eq!(at("src/main.rs", 8), "…main.rs");
    assert_eq!(
        (at("src/main.rs", 1), at("src/main.rs", 0), at("", 0)),
        ("…".into(), String::new(), String::new())
    );
}

#[test]
fn a_long_row_goes_on_below_when_its_list_wraps() {
    let frame = frame(vec![listing(&["abcdefgh", "xy", "last"], 2, true)]);
    let laid = frame.laid_out(size(3, 5), one_cell_each);
    assert_eq!(texts(&laid), ["xy", "las", "t", "", ""], "the selected one is whole");
    let selected = laid.rows.iter().filter(|row| row.selected).count();
    assert_eq!(selected, 2);
    let laid = frame.laid_out(size(3, 6), one_cell_each);
    assert_eq!(texts(&laid), ["abc", "def", "gh", "xy", "las", "t"]);
}

thread_local! {
    static MOST_BYTES_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn watched(text: &str) -> Vec<(&str, u8)> {
    MOST_BYTES_READ.with(|most| most.set(most.get().max(text.len())));
    one_cell_each(text)
}

#[test]
fn of_a_long_text_only_what_may_show_is_laid_out() {
    let long = "x".repeat(1 << 20);
    for wrap in [true, false] {
        let laid = frame(vec![listing(&[&long, "next"], 0, wrap)]).laid_out(size(20, 4), watched);
        assert_eq!(laid.rows[0].text(), "x".repeat(20));
        assert_eq!(laid.rows[3].text(), if wrap { "x".repeat(20) } else { String::new() });
        let most = MOST_BYTES_READ.with(std::cell::Cell::take);
        assert!(most < 20_000, "{most} bytes were cut into clusters for four short rows");
    }
}

/// A letter and the accents on it are one cell.
fn accented(text: &str) -> Vec<(&str, u8)> {
    let starts = text.char_indices().filter(|(_, c)| *c != '\u{301}').map(|(at, _)| at);
    let starts: Vec<usize> = starts.chain([text.len()]).collect();
    starts.windows(2).map(|ends| (&text[ends[0]..ends[1]], 1)).collect()
}

#[test]
fn a_letter_with_many_accents_leaves_room_for_the_next() {
    let text = format!("a{}bc", "\u{301}".repeat(1000));
    for wrap in [true, false] {
        let laid = frame(vec![listing(&[&text], 0, wrap)]).laid_out(size(2, 1), accented);
        assert!(laid.rows[0].text().ends_with('b'), "{wrap}");
    }
}

#[test]
fn text_is_cut_and_wrapped_between_clusters_and_loses_control_characters() {
    fn two_each(text: &str) -> Vec<(&str, u8)> {
        one_cell_each(text).into_iter().map(|(cluster, _)| (cluster, 2)).collect()
    }
    let row = Row::plain("a\u{1b}b\nc");
    assert_eq!(line(&row, 5, two_each).text(), "ab");
    let rows: Vec<String> = wrapped(&row, 5, 99, two_each).iter().map(LaidRow::text).collect();
    assert_eq!(rows, ["ab", "c"]);
    assert_eq!(
        wrapped(&row, 1, 99, two_each).len(),
        3,
        "a letter to a row, though it does not fit"
    );
}

#[test]
fn columns_line_up_and_leave_in_turn_when_there_is_no_room() {
    let column = |width, min, drop| Column { width, min, drop, ..Column::default() };
    let columns = [
        Column { align: Align::Right, ..column(Some(4), 0, Some(2)) },
        Column { cut: Cut::Start, ..column(None, 6, None) },
        column(Some(5), 0, Some(1)),
    ];
    let row =
        Row { spans: ["12", "src/main.rs", "today"].map(Span::plain).into(), ..Row::default() };
    let at = |cols| in_columns(&row, &columns, cols, one_cell_each).text();
    assert_eq!(at(24), "  12 src/main.rs   today");
    assert_eq!(at(19), "  12 …main.rs today");
    assert_eq!(at(16), "  12 src/main.rs", "the last column went first");
    assert_eq!(at(10), "…c/main.rs");
    assert_eq!(at(4), "….rs");
    assert_eq!(at(0), "");
}

#[test]
fn a_text_longer_than_its_pane_scrolls_under_its_prompt_to_show_the_cursor() {
    let row = Row { spans: vec![Span::plain("> "), Span::plain("abcdefgh")], ..Row::default() };
    let part = Part { id: Some("box".into()), ..Part::from(row) };
    let at = |letters: usize| {
        let cursor = Cursor { part: 0, in_filter: false, at_byte: 2 + letters, prompt_bytes: 2 };
        let frame = Frame { parts: vec![part.clone()], cursor: Some(cursor) };
        let laid = frame.laid_out(size(6, 1), one_cell_each);
        (laid.rows[0].text(), laid.cursor.unwrap().1)
    };
    assert_eq!(at(0), ("> abcd".into(), 2));
    assert_eq!(at(3), ("> abcd".into(), 5));
    assert_eq!(at(8), ("> fgh".into(), 5));
}

#[test]
fn a_click_on_the_prompt_of_a_scrolled_text_is_at_its_start() {
    let row = Row { spans: vec![Span::plain("> "), Span::plain("abcdefgh")], ..Row::default() };
    let part = Part { id: Some("box".into()), ..Part::from(row) };
    let cursor = Cursor { part: 0, in_filter: false, at_byte: 10, prompt_bytes: 2 };
    let frame = Frame { parts: vec![part], cursor: Some(cursor) };
    let at = |col| frame.under((0, col), size(6, 1), one_cell_each).unwrap().at_byte;
    assert_eq!([at(0), at(1)], [Some(0), Some(1)]);
    assert_eq!([at(2), at(4)], [Some(7), Some(9)], "the f and the h");
}

#[test]
fn a_cell_is_of_the_piece_and_the_item_or_letter_drawn_there() {
    let input = Row { spans: vec![Span::plain("> "), Span::plain("abcd")], ..Row::default() };
    let input = Part { id: Some("box".into()), ..Part::from(input) };
    let list = listing(&["one", "two"], 0, false);
    let frame = frame(vec![Row::plain("title").into(), input, list]);
    let at = |row, col| frame.under((row, col), size(10, 6), one_cell_each);
    assert_eq!(at(0, 0), None);
    let letter = |at_byte| Some(Under { piece: "box".into(), item: None, at_byte: Some(at_byte) });
    assert_eq!(at(1, 4), letter(4));
    assert_eq!(at(1, 9), letter(6));
    let item = |item| Some(Under { piece: "list".into(), item, at_byte: None });
    assert_eq!(at(3, 7), item(Some(Key::Text("two".into()))));
    assert_eq!(at(5, 0), item(None));
}
