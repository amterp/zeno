use std::sync::Mutex;

use serde_json::json;
use zeno_core::input::Chord;

use super::*;
use crate::layout::{LaidRow, one_cell_each};
use crate::memory::{ListOf, MemoryList, Room};
use crate::source::{Page, Paged, Ticket};

const SIZE: Size = Size { cols: 20, rows: 4 };

fn map(value: Json) -> JsonMap {
    serde_json::from_value(value).unwrap()
}

/// A list of `count` lines, each `line 1` and so on.
fn lines(count: usize) -> Arc<MemoryList> {
    let lines =
        MemoryList::new(ListOf { text: Some("text".into()), ..ListOf::default() }, Room::default());
    let values = (1..=count).map(|line| map(json!({ "text": format!("line {line}") })));
    lines.set(values.collect()).unwrap();
    Arc::new(lines)
}

fn paths(paths: &[&str]) -> Arc<MemoryList> {
    let files =
        MemoryList::new(ListOf { key: Some("path".into()), ..ListOf::default() }, Room::default());
    files.set(paths.iter().map(|path| map(json!({ "path": path }))).collect()).unwrap();
    Arc::new(files)
}

fn selecting(id: &str, source: &Arc<MemoryList>) -> List {
    let source: Arc<dyn ListSource> = Arc::clone(source) as _;
    List { selected: Some("selected".into()), ..List::new(id, source) }
}

/// A board with these pieces, settled.
fn board(pieces: Vec<Piece>, fields: &mut JsonMap) -> Board {
    let mut board = Board::new(SIZE, one_cell_each);
    board.set_pieces(pieces).unwrap();
    board.settle(fields);
    board
}

fn key(chord: &str) -> RowsInput {
    RowsInput::Key(Chord::parse(chord).unwrap().pressed())
}

fn press(board: &mut Board, chord: &str, fields: &mut JsonMap) -> Outcome {
    let outcome = board.input(key(chord), &Bindings::default(), fields).unwrap();
    board.settle(fields);
    outcome
}

/// A frame with a row for each item that shows its text.
fn drawn(board: &mut Board, fields: &mut JsonMap) -> Frame {
    let wanted = board.wanted();
    let made = wanted.iter().map(|wanted| match &wanted.item {
        Item::Given { value, .. } => {
            Row::plain(value.values().next().and_then(Json::as_str).unwrap_or_default())
        }
        other => panic!("{other:?} is not in a list in memory"),
    });
    let made = made.collect();
    board.frame(fields, wanted, made).unwrap()
}

/// Each row's text, with `>` before the selected one.
fn screen(board: &mut Board, fields: &mut JsonMap) -> Vec<String> {
    let size = board.size;
    let laid = drawn(board, fields).laid_out(size, one_cell_each);
    let text = |row: &LaidRow| format!("{}{}", if row.selected { ">" } else { "" }, row.text());
    laid.rows.iter().map(text).collect()
}

/// A list whose machine answers when the test says so.
#[derive(Debug)]
struct Slow {
    list: Arc<MemoryList>,
    shown: Mutex<Arc<Shown>>,
}

impl Slow {
    fn answer(&self) {
        *self.shown.lock().unwrap() = self.list.shown();
    }
}

impl ListSource for Slow {
    fn ask(&self, asked: Asked) {
        self.list.ask(asked);
    }

    fn asked(&self) -> Option<Asked> {
        self.list.asked()
    }

    fn shown(&self) -> Arc<Shown> {
        Arc::clone(&self.shown.lock().unwrap())
    }

    fn reload(&self) {}

    fn page(&self, asked: Asked, done: Paged) -> Ticket {
        self.list.page(asked, done)
    }
}

#[test]
fn a_move_waits_only_for_an_item_that_is_not_there_yet() {
    let list = lines(100);
    let slow = Arc::new(Slow { shown: Mutex::new(list.shown()), list: Arc::clone(&list) });
    let source: Arc<dyn ListSource> = Arc::clone(&slow) as _;
    let list = List { source, filter: Some("filter".into()), ..selecting("lines", &list) };
    let mut fields = JsonMap::new();
    let mut board = board(vec![Piece::List(list)], &mut fields);
    slow.answer();
    board.settle(&mut fields);
    assert_eq!(fields["selected"], 1);

    press(&mut board, "down", &mut fields);
    press(&mut board, "down", &mut fields);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(3), false));

    press(&mut board, "end", &mut fields);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(3), true));
    slow.answer();
    board.settle(&mut fields);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(100), false));

    fields.insert("filter".into(), "line 42".into());
    board.settle(&mut fields);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(100), true));
    slow.answer();
    board.settle(&mut fields);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(42), false));
}

/// A list of `line 1` to `line 100` whose answers the test lets through, and a board that shows it.
fn answering() -> (Arc<Slow>, Board, JsonMap) {
    let list = lines(100);
    let slow = Arc::new(Slow { shown: Mutex::new(list.shown()), list: Arc::clone(&list) });
    let source: Arc<dyn ListSource> = Arc::clone(&slow) as _;
    let list = List { source, filter: Some("filter".into()), ..selecting("lines", &list) };
    let mut fields = JsonMap::new();
    let mut board = board(vec![Piece::List(list)], &mut fields);
    slow.answer();
    board.settle(&mut fields);
    (slow, board, fields)
}

#[test]
fn a_move_after_a_filter_starts_from_what_the_filter_selects() {
    let (slow, mut board, mut fields) = answering();
    fields.insert("filter".into(), "line 5".into());
    board.settle(&mut fields);
    press(&mut board, "down", &mut fields);
    let wheel = RowsInput::Wheel { piece: "lines".into(), rows: 3 };
    board.input(wheel, &Bindings::default(), &mut fields).unwrap();
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(1), true));
    slow.answer();
    board.settle(&mut fields);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(50), false), "the one after 5");
}

#[test]
fn a_move_starts_from_an_answer_that_has_just_come() {
    let (slow, mut board, mut fields) = answering();
    press(&mut board, "down", &mut fields);
    fields.insert("filter".into(), "line 5".into());
    board.settle(&mut fields);
    slow.answer();
    press(&mut board, "down", &mut fields);
    assert_eq!(fields["selected"], 50, "the one after 5, which the filter selects first");
}

#[test]
fn a_move_waits_for_the_filter_s_place_when_the_answer_is_to_another_size() {
    let (slow, mut board, mut fields) = answering();
    press(&mut board, "down", &mut fields);
    fields.insert("filter".into(), "line 5".into());
    board.settle(&mut fields);
    slow.answer();
    board.resize(Size { rows: 3, ..SIZE });
    board.settle(&mut fields);
    press(&mut board, "down", &mut fields);
    slow.answer();
    board.settle(&mut fields);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(50), false));
}

#[test]
fn a_move_that_has_not_ended_ends_when_the_filter_changes() {
    let (slow, mut board, mut fields) = answering();
    press(&mut board, "end", &mut fields);
    assert!(board.is_moving());
    fields.insert("filter".into(), "line 5".into());
    board.settle(&mut fields);
    slow.answer();
    board.settle(&mut fields);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(5), false));
}

#[test]
fn a_move_that_has_not_ended_ends_when_the_list_fails() {
    for state in [State::Failed("no".into()), State::NotConnected("devenv".into())] {
        let (slow, mut board, mut fields) = answering();
        press(&mut board, "end", &mut fields);
        let failed = Shown { state, ..(*slow.shown()).clone() };
        *slow.shown.lock().unwrap() = Arc::new(failed);
        board.settle(&mut fields);
        assert!(!board.is_moving());
        slow.answer();
        board.settle(&mut fields);
        slow.answer();
        board.settle(&mut fields);
        assert_eq!(fields["selected"], 1);
    }
}

#[test]
fn a_list_with_no_row_to_draw_in_keeps_its_place() {
    let mut fields = JsonMap::new();
    let list = selecting("text", &lines(9));
    let title = || Piece::Line(Row::plain("title"));
    let mut board = board(vec![title(), Piece::List(list)], &mut fields);
    press(&mut board, "down", &mut fields);
    board.resize(Size { rows: 1, ..SIZE });
    board.settle(&mut fields);
    press(&mut board, "down", &mut fields);
    assert_eq!(fields["selected"], 3);
    board.resize(SIZE);
    board.settle(&mut fields);
    assert_eq!(screen(&mut board, &mut fields), ["title", ">line 3", "line 4", "line 5"]);
}

#[test]
fn a_list_and_its_field_follow_each_other() {
    let mut fields = JsonMap::new();
    let mut board = board(vec![Piece::List(selecting("text", &lines(9)))], &mut fields);
    assert_eq!(fields["selected"], 1);
    for chord in ["down", "j", "j", "j"] {
        assert_eq!(press(&mut board, chord, &mut fields), Outcome::Done);
    }
    assert_eq!(fields["selected"], 5);
    assert_eq!(screen(&mut board, &mut fields), ["line 2", "line 3", "line 4", ">line 5"]);
    press(&mut board, "k", &mut fields);
    assert_eq!(screen(&mut board, &mut fields), ["line 2", "line 3", ">line 4", "line 5"]);
    press(&mut board, "ctrl+d", &mut fields);
    assert_eq!(fields["selected"], 6);
    press(&mut board, "shift+g", &mut fields);
    press(&mut board, "down", &mut fields);
    assert_eq!(fields["selected"], 9);
    press(&mut board, "g", &mut fields);
    assert_eq!(fields["selected"], 1);

    fields.insert("selected".into(), json!(8));
    board.settle(&mut fields);
    assert_eq!(screen(&mut board, &mut fields), ["line 5", "line 6", "line 7", ">line 8"]);
}

#[test]
fn an_item_far_outside_what_was_read_is_reached() {
    let mut fields = map(json!({ "selected": 5000 }));
    let mut board = board(vec![Piece::List(selecting("text", &lines(9000)))], &mut fields);
    assert_eq!(screen(&mut board, &mut fields)[3], ">line 5000");
    for _ in 0..100 {
        press(&mut board, "pageup", &mut fields);
    }
    assert_eq!(fields["selected"], 4600);
}

#[test]
fn what_takes_the_place_of_an_item_that_is_gone_is_selected() {
    let files = paths(&["a", "b", "c", "d"]);
    let mut fields = map(json!({ "selected": "c" }));
    let mut board = board(vec![Piece::List(selecting("files", &files))], &mut fields);
    files.set(["a", "b", "d"].map(|path| map(json!({ "path": path }))).into()).unwrap();
    board.settle(&mut fields);
    assert_eq!(fields["selected"], "d");
    files.set(vec![map(json!({ "path": "a" }))]).unwrap();
    board.settle(&mut fields);
    assert_eq!(fields["selected"], "a");
    files.set(Vec::new()).unwrap();
    board.settle(&mut fields);
    assert!(!fields.contains_key("selected"));
}

#[test]
fn a_filter_that_hides_the_selected_item_selects_its_neighbor() {
    let mut fields = map(json!({ "selected": 7, "filter": "" }));
    let list = List { filter: Some("filter".into()), ..selecting("text", &lines(30)) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    fields.insert("filter".into(), json!("LINE 1"));
    board.settle(&mut fields);
    assert_eq!(fields["selected"], 10, "of 1, 10, 11 and on");
    fields.insert("filter".into(), json!("nothing has this"));
    board.settle(&mut fields);
    assert!(!fields.contains_key("selected"));
}

#[test]
fn a_list_that_loads_again_moves_from_where_it_was() {
    let list = lines(100);
    let loading = |total: usize| Shown {
        asked: Asked::default(),
        state: State::Loading,
        page: Page { total, ..Page::default() },
        generation: 0,
    };
    let wheel = || RowsInput::Wheel { piece: "lines".into(), rows: 10 };
    let moves = [
        vec![key("down")],
        vec![key("up")],
        vec![key("end")],
        vec![key("end"), key("up")],
        vec![wheel()],
    ];
    let both = |inputs: Vec<RowsInput>| [(inputs.clone(), 0), (inputs, 100)];
    for (inputs, total) in moves.into_iter().flat_map(both) {
        let mut fields = map(json!({ "selected": 50 }));
        let mut ready = board(vec![Piece::List(selecting("lines", &list))], &mut fields);
        for input in inputs.clone() {
            ready.input(input, &Bindings::default(), &mut fields).unwrap();
            ready.settle(&mut fields);
        }
        let lands_on = fields["selected"].clone();
        assert_ne!(lands_on, 50, "{inputs:?}");

        let slow = Arc::new(Slow { shown: Mutex::new(list.shown()), list: Arc::clone(&list) });
        let source: Arc<dyn ListSource> = Arc::clone(&slow) as _;
        let mut fields = map(json!({ "selected": 50 }));
        let pieces = vec![Piece::List(List { source, ..selecting("lines", &list) })];
        let mut board = board(pieces, &mut fields);
        slow.answer();
        board.settle(&mut fields);
        assert_eq!((&fields["selected"], board.is_moving()), (&json!(50), false));

        *slow.shown.lock().unwrap() = Arc::new(loading(total));
        board.settle(&mut fields);
        for input in inputs.clone() {
            board.input(input, &Bindings::default(), &mut fields).unwrap();
            board.settle(&mut fields);
        }
        assert_eq!((&fields["selected"], board.is_moving()), (&json!(50), true), "{inputs:?}");
        // Once for the item it was at, and once for the one that the moves end on.
        for _ in 0..2 {
            slow.answer();
            board.settle(&mut fields);
        }
        assert_eq!((&fields["selected"], board.is_moving()), (&lands_on, false), "{inputs:?}");
    }
}

/// A list by its items' `path` that has nothing yet, in a board where `b` is selected.
fn loading() -> (Arc<MemoryList>, Board, JsonMap) {
    let of = ListOf { key: Some("path".into()), ..ListOf::default() };
    let files = Arc::new(MemoryList::new(of, Room::default()));
    let mut fields = map(json!({ "selected": "b" }));
    let board = board(vec![Piece::List(selecting("files", &files))], &mut fields);
    (files, board, fields)
}

fn four() -> Vec<JsonMap> {
    ["a", "b", "c", "d"].map(|path| map(json!({ "path": path }))).to_vec()
}

#[test]
fn a_list_that_is_still_loading_leaves_its_field_alone_and_keeps_its_moves() {
    let (files, mut board, mut fields) = loading();
    assert_eq!(screen(&mut board, &mut fields), ["Loading", "", "", ""]);
    assert!(!board.is_moving());
    for key in ["down", "down", "k"] {
        press(&mut board, key, &mut fields);
    }
    assert_eq!((&fields["selected"], board.is_moving()), (&json!("b"), true));

    files.set(four()).unwrap();
    board.settle(&mut fields);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!("c"), false));
    board.settle(&mut fields);
    assert_eq!(fields["selected"], "c");
}

#[test]
fn a_move_that_waits_for_a_list_ends_when_the_type_selects_an_item() {
    let (files, mut board, mut fields) = loading();
    press(&mut board, "down", &mut fields);
    fields.insert("selected".into(), json!("a"));
    board.settle(&mut fields);
    assert!(!board.is_moving());
    files.set(four()).unwrap();
    board.settle(&mut fields);
    assert_eq!(fields["selected"], "a");
}

#[test]
fn a_move_that_waits_for_a_list_ends_when_the_list_fails() {
    for state in [State::Failed("no".into()), State::NotConnected("devenv".into())] {
        let list = lines(9);
        let shown =
            |state| Arc::new(Shown { state, page: Page::default(), ..(*list.shown()).clone() });
        let slow =
            Arc::new(Slow { shown: Mutex::new(shown(State::Loading)), list: Arc::clone(&list) });
        let source: Arc<dyn ListSource> = Arc::clone(&slow) as _;
        let pieces = vec![Piece::List(List { source, ..selecting("lines", &list) })];
        let mut fields = map(json!({ "selected": 4 }));
        let mut board = board(pieces, &mut fields);
        press(&mut board, "down", &mut fields);
        assert!(board.is_moving());
        *slow.shown.lock().unwrap() = shown(state);
        board.settle(&mut fields);
        assert!(!board.is_moving());
        slow.answer();
        board.settle(&mut fields);
        assert_eq!(fields["selected"], 4);
    }
}

#[test]
fn a_board_can_be_told_to_drop_its_moves() {
    let (files, mut board, mut fields) = loading();
    press(&mut board, "down", &mut fields);
    board.drop_moves();
    assert!(!board.is_moving());
    files.set(four()).unwrap();
    board.settle(&mut fields);
    assert_eq!(fields["selected"], "b");
}

#[test]
fn a_list_that_follows_stays_at_its_end_until_it_is_moved_up() {
    let log = lines(6);
    let mut fields = map(json!({ "following": true }));
    let list = List { follow: Some("following".into()), ..selecting("log", &log) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    assert_eq!(fields["selected"], 6);
    log.append(vec![map(json!({ "text": "line 7" }))]).unwrap();
    board.settle(&mut fields);
    assert_eq!(fields["selected"], 7);

    press(&mut board, "up", &mut fields);
    assert_eq!((&fields["selected"], &fields["following"]), (&json!(6), &json!(false)));
    log.append(vec![map(json!({ "text": "line 8" }))]).unwrap();
    board.settle(&mut fields);
    assert_eq!(fields["selected"], 6);
    press(&mut board, "shift+g", &mut fields);
    assert_eq!((&fields["selected"], &fields["following"]), (&json!(8), &json!(true)));
}

#[test]
fn the_selected_item_stays_on_its_row_while_older_ones_go() {
    let log = MemoryList::new(ListOf { max_items: Some(8), ..ListOf::default() }, Room::default());
    let log = Arc::new(log);
    let line = |line: i32| map(json!({ "text": format!("line {line}") }));
    log.set((1..=8).map(line).collect()).unwrap();
    let mut fields = map(json!({ "selected": 6 }));
    let mut board = board(vec![Piece::List(selecting("log", &log))], &mut fields);
    press(&mut board, "k", &mut fields);
    let before = screen(&mut board, &mut fields);
    log.append(vec![line(9), line(10)]).unwrap();
    board.settle(&mut fields);
    assert_eq!(screen(&mut board, &mut fields), before);
}

#[test]
fn a_list_that_selects_nothing_scrolls_and_stops_with_its_last_item_at_the_bottom() {
    let mut fields = map(json!({ "top": 3 }));
    let source: Arc<dyn ListSource> = lines(9);
    let list = List { top: Some("top".into()), ..List::new("text", source) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    assert_eq!(screen(&mut board, &mut fields), ["line 3", "line 4", "line 5", "line 6"]);
    press(&mut board, "down", &mut fields);
    assert_eq!(fields["top"], 4);
    press(&mut board, "shift+g", &mut fields);
    assert_eq!(fields["top"], 6);
}

#[test]
fn a_list_with_no_fields_at_all_still_scrolls() {
    let mut fields = JsonMap::new();
    let source: Arc<dyn ListSource> = lines(9);
    let mut board = board(vec![Piece::List(List::new("text", source))], &mut fields);
    press(&mut board, "down", &mut fields);
    assert_eq!(screen(&mut board, &mut fields)[0], "line 2");
    assert!(fields.is_empty());
}

#[test]
fn a_list_can_keep_the_first_row_on_screen_in_a_field_too() {
    let mut fields = map(json!({ "selected": 5 }));
    let list = List { top: Some("top".into()), ..selecting("text", &lines(9)) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    assert_eq!(fields["top"], 2);
    fields.insert("top".into(), json!(4));
    board.settle(&mut fields);
    assert_eq!((&fields["top"], &fields["selected"]), (&json!(4), &json!(5)));
}

#[test]
fn another_source_is_another_list() {
    let mut fields = JsonMap::new();
    let mut board = board(vec![Piece::List(selecting("files", &lines(9)))], &mut fields);
    press(&mut board, "shift+g", &mut fields);
    let other = paths(&["a", "b", "c"]);
    board.set_pieces(vec![Piece::List(selecting("files", &other))]).unwrap();
    board.settle(&mut fields);
    assert_eq!(fields["selected"], "a");
}

#[test]
fn lists_share_the_rows_that_are_left_and_tab_passes_the_keys() {
    let (one, two) = (lines(9), lines(9));
    let source: Arc<dyn ListSource> = Arc::clone(&two) as _;
    let mut fields = JsonMap::new();
    let pieces = vec![
        Piece::Line(Row::plain("Files")),
        Piece::List(selecting("one", &one)),
        Piece::List(List { height: Some(1), ..List::new("two", source) }),
    ];
    let mut board = board(pieces, &mut fields);
    assert_eq!(screen(&mut board, &mut fields), ["Files", ">line 1", "line 2", "line 1"]);
    assert_eq!(board.focus(), Some("one"));
    press(&mut board, "tab", &mut fields);
    press(&mut board, "down", &mut fields);
    assert_eq!(screen(&mut board, &mut fields), ["Files", ">line 1", "line 2", "line 2"]);
    board.command("one.down", &mut fields).unwrap();
    assert_eq!(fields["selected"], 2);
    let why = board.command("three.down", &mut fields).unwrap_err();
    assert_eq!(why, "there is no list `three`");
    assert!(board.command("fly", &mut fields).unwrap_err().contains("no command `fly`, only down"));
}

fn typing(id: &str, field: &str) -> Piece {
    let prompt = vec![Span::plain("> ")];
    Piece::Input(Input { id: id.into(), field: field.into(), prompt })
}

#[test]
fn an_input_with_the_keys_takes_text_and_leaves_the_other_keys() {
    let mut fields = JsonMap::new();
    let mut board = board(vec![typing("box", "text")], &mut fields);
    let keys = ["h", "ctrl+s"].map(|chord| (chord.to_string(), Bound::Function));
    let (bindings, _) = Bindings::read(keys);
    let mut give = |input| board.input(input, &bindings, &mut fields).unwrap();
    assert_eq!(give(key("h")), Outcome::Done, "the type's own `h` is a letter here");
    give(RowsInput::Text("é".into()));
    give(RowsInput::Paste("one\r\ntwo\t!".into()));
    give(key("backspace"));
    let submitted = Outcome::Submit { id: "box".into(), text: "héone two".into() };
    assert_eq!(give(key("enter")), submitted);
    assert_eq!(give(key("esc")), Outcome::Cancel { id: "box".into() });
    assert_eq!(give(key("ctrl+s")), Outcome::Run { chord: "ctrl+s".into() });
    assert!(board.takes_text());
    assert_eq!(screen(&mut board, &mut fields)[0], "> héone two");
}

/// Enter submits an input before the type hears of it, and the keypad's Enter does so only where the
/// type has nothing on it.
#[test]
fn the_keypads_enter_is_enter_in_rows_unless_the_type_binds_it() {
    let submitted = || Outcome::Submit { id: "box".into(), text: "hi".into() };
    let run = |chord: &str| Outcome::Run { chord: chord.into() };
    let cases: [(bool, &str, &[&str], Outcome); 9] = [
        (true, "NumpadEnter", &[], submitted()),
        (true, "NumpadEnter", &["enter"], submitted()),
        (true, "NumpadEnter", &["NumpadEnter"], run("NumpadEnter")),
        (true, "NumpadEnter", &["enter", "NumpadEnter"], run("NumpadEnter")),
        (true, "cmd+NumpadEnter", &["cmd+enter"], run("cmd+enter")),
        (false, "NumpadEnter", &[], Outcome::Ignored),
        (false, "NumpadEnter", &["enter"], run("enter")),
        (false, "NumpadEnter", &["enter", "NumpadEnter"], run("NumpadEnter")),
        (false, "ctrl+shift+NumpadEnter", &["ctrl+shift+enter"], run("ctrl+shift+enter")),
    ];
    for (typing_text, pressed, chords, does) in cases {
        let mut fields = map(json!({ "text": "hi" }));
        let piece = if typing_text {
            typing("box", "text")
        } else {
            Piece::List(selecting("list", &lines(3)))
        };
        let mut board = board(vec![piece], &mut fields);
        let bound = chords.iter().map(|chord| ((*chord).to_string(), Bound::Function));
        let (bindings, _) = Bindings::read(bound);
        let done = board.input(key(pressed), &bindings, &mut fields).unwrap();
        assert_eq!(done, does, "{pressed} in an input: {typing_text}, with {chords:?}");
    }
}

#[test]
fn the_cursor_moves_in_an_input_and_a_click_puts_it_there() {
    let mut fields = map(json!({ "text": "one two" }));
    let mut board = board(vec![typing("box", "text")], &mut fields);
    let col = |board: &mut Board, fields: &mut JsonMap| {
        drawn(board, fields).laid_out(SIZE, one_cell_each).cursor.unwrap().1
    };
    assert_eq!(col(&mut board, &mut fields), 9);
    press(&mut board, "alt+left", &mut fields);
    assert_eq!(col(&mut board, &mut fields), 6);
    press(&mut board, "x", &mut fields);
    press(&mut board, "ctrl+w", &mut fields);
    assert_eq!(fields["text"], "one two", "back over the word begun with x");
    press(&mut board, "ctrl+k", &mut fields);
    assert_eq!(fields["text"], "one ");
    let under = drawn(&mut board, &mut fields).under((0, 3), SIZE, one_cell_each).unwrap();
    board.input(RowsInput::Click(under), &Bindings::default(), &mut fields).unwrap();
    press(&mut board, "delete", &mut fields);
    assert_eq!(fields["text"], "oe ");
    fields.insert("text".into(), json!("set by the type"));
    assert_eq!(col(&mut board, &mut fields), 17);
}

#[test]
fn a_slash_edits_the_filter_of_the_list_that_has_the_keys() {
    let mut fields = map(json!({ "filter": "" }));
    let list = List { filter: Some("filter".into()), ..selecting("text", &lines(30)) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    assert!(!board.takes_text());
    press(&mut board, "/", &mut fields);
    assert!(board.takes_text());
    press(&mut board, "2", &mut fields);
    assert_eq!(screen(&mut board, &mut fields), [">line 2", "line 12", "line 20", "/2"]);
    let cursor = drawn(&mut board, &mut fields).laid_out(SIZE, one_cell_each).cursor;
    assert_eq!(cursor, Some((3, 2)));
    press(&mut board, "down", &mut fields);
    assert_eq!(fields["selected"], 12);

    press(&mut board, "enter", &mut fields);
    assert!(!board.takes_text());
    press(&mut board, "j", &mut fields);
    assert_eq!((&fields["selected"], &fields["filter"]), (&json!(20), &json!("2")));
    assert_eq!(screen(&mut board, &mut fields)[3], "/2");
    assert_eq!(press(&mut board, "esc", &mut fields), Outcome::Done);
    assert_eq!((&fields["selected"], &fields["filter"]), (&json!(20), &json!("")));
    assert_eq!(press(&mut board, "esc", &mut fields), Outcome::Ignored);

    press(&mut board, "/", &mut fields);
    press(&mut board, "7", &mut fields);
    press(&mut board, "esc", &mut fields);
    assert_eq!((board.takes_text(), &fields["filter"]), (false, &json!("")));
}

#[test]
fn a_field_that_many_pieces_share_is_copied_only_for_those_that_show_it() {
    const LONG: usize = 60 * 1024;
    let input = |at| {
        let prompt = vec![Span::plain("> ")];
        Piece::Input(Input { id: format!("i{at}"), field: "text".into(), prompt })
    };
    let list = |at| {
        Piece::List(List { filter: Some("text".into()), ..selecting(&format!("l{at}"), &lines(1)) })
    };
    let pieces = (0..300).map(input).chain((0..10).map(list)).collect();
    let mut fields = map(json!({ "text": "x".repeat(LONG) }));
    let mut board = board(pieces, &mut fields);
    board.set_focus("i200").unwrap();
    let frame = drawn(&mut board, &mut fields);
    let rows = frame.parts.iter().flat_map(|part| {
        part.rows.iter().map(|row| &row.row).chain(&part.filter).flat_map(|row| &row.spans)
    });
    let long = rows.filter(|span| span.text.len() == LONG).count();
    assert_eq!(long, 5, "the 4 on screen and the one that has the keys");
    let cursor = frame.cursor.expect("text goes to an input off the screen too");
    assert_eq!((cursor.part, cursor.at_byte), (200, LONG + 2));
}

#[test]
fn a_slash_goes_to_the_input_that_shows_the_filter() {
    let mut fields = map(json!({ "filter": "" }));
    let list = List { filter: Some("filter".into()), ..selecting("text", &lines(30)) };
    let mut board = board(vec![typing("search", "filter"), Piece::List(list)], &mut fields);
    assert_eq!(board.focus(), Some("text"));
    press(&mut board, "/", &mut fields);
    assert_eq!(board.focus(), Some("search"));
    press(&mut board, "7", &mut fields);
    assert_eq!(screen(&mut board, &mut fields), ["> 7", ">line 7", "line 17", "line 27"]);
}

#[test]
fn a_click_selects_an_item_and_gives_its_list_the_keys() {
    let mut fields = map(json!({ "following": true }));
    let list =
        List { follow: Some("following".into()), height: Some(2), ..selecting("log", &lines(9)) };
    let source: Arc<dyn ListSource> = lines(9);
    let pieces = vec![Piece::List(List::new("other", source)), Piece::List(list)];
    let mut board = board(pieces, &mut fields);
    assert_eq!(screen(&mut board, &mut fields), ["line 1", "line 2", "line 8", ">line 9"]);
    let under = drawn(&mut board, &mut fields).under((2, 0), SIZE, one_cell_each).unwrap();
    board.input(RowsInput::Click(under), &Bindings::default(), &mut fields).unwrap();
    board.settle(&mut fields);
    assert_eq!(board.focus(), Some("log"));
    assert_eq!((&fields["selected"], &fields["following"]), (&json!(8), &json!(false)));
}

#[test]
fn the_wheel_scrolls_and_takes_the_selection_along_only_at_the_edge() {
    let mut fields = map(json!({ "selected": 3 }));
    let mut board = board(vec![Piece::List(selecting("text", &lines(9)))], &mut fields);
    let mut wheel = |rows| {
        let input = RowsInput::Wheel { piece: "text".into(), rows };
        board.input(input, &Bindings::default(), &mut fields).unwrap();
        screen(&mut board, &mut fields)
    };
    assert_eq!(wheel(2), [">line 3", "line 4", "line 5", "line 6"]);
    assert_eq!(wheel(1), [">line 4", "line 5", "line 6", "line 7"]);
    assert_eq!(wheel(50), [">line 6", "line 7", "line 8", "line 9"]);
    assert_eq!(wheel(-5), ["line 1", "line 2", "line 3", ">line 4"]);
}

#[test]
fn the_selected_row_of_a_list_that_wraps_is_whole() {
    let long = "a row of thirty cells, no less";
    let list =
        MemoryList::new(ListOf { text: Some("text".into()), ..ListOf::default() }, Room::default());
    list.set((0..9).map(|_| map(json!({ "text": long }))).collect()).unwrap();
    let mut fields = JsonMap::new();
    let list = List { wrap: true, ..selecting("text", &Arc::new(list)) };
    let mut board = board(vec![Piece::List(list.clone())], &mut fields);
    let selected = |board: &mut Board, fields: &mut JsonMap| -> Vec<bool> {
        screen(board, fields).iter().map(|row| row.starts_with('>')).collect()
    };
    assert_eq!(selected(&mut board, &mut fields), [true, true, false, false]);
    press(&mut board, "j", &mut fields);
    press(&mut board, "j", &mut fields);
    assert_eq!(selected(&mut board, &mut fields), [false, false, true, true]);
    press(&mut board, "k", &mut fields);
    assert_eq!(selected(&mut board, &mut fields), [true, true, false, false], "it does not scroll");

    let columns: Arc<[crate::piece::Column]> = vec![crate::piece::Column::default()].into();
    let why = board.set_pieces(vec![Piece::List(List { columns, ..list })]).unwrap_err();
    assert!(why.contains("`columns`"), "{why}");
}

#[test]
fn a_types_own_key_goes_before_the_ones_every_list_has() {
    let mut fields = JsonMap::new();
    let mut board = board(vec![Piece::List(selecting("text", &lines(9)))], &mut fields);
    let bound = [
        ("j", Bound::Function),
        ("x", Bound::Command("bottom".into())),
        ("y", Bound::Command("flip".into())),
    ];
    let (bindings, _) = Bindings::read(bound.map(|(chord, does)| (chord.to_string(), does)));
    let mut give = |chord: &str| board.input(key(chord), &bindings, &mut fields);
    assert_eq!(give("j"), Ok(Outcome::Run { chord: "j".into() }));
    assert_eq!(give("x"), Ok(Outcome::Done));
    assert_eq!(give("q"), Ok(Outcome::Ignored));
    assert_eq!(give("cmd+down"), Ok(Outcome::Ignored));
    assert!(give("y").is_err());
    assert_eq!(fields["selected"], 9);
}

#[test]
fn a_copy_put_back_undoes_a_step() {
    let mut fields = JsonMap::new();
    let mut board = board(vec![Piece::List(selecting("text", &lines(9)))], &mut fields);
    let before = (board.clone(), fields.clone());
    press(&mut board, "shift+g", &mut fields);
    (board, fields) = before;
    board.settle(&mut fields);
    assert_eq!(screen(&mut board, &mut fields), [">line 1", "line 2", "line 3", "line 4"]);
}

#[test]
fn pieces_that_could_not_be_told_apart_are_refused() {
    let mut board = Board::new(SIZE, one_cell_each);
    let list = |id: &str| Piece::List(selecting(id, &lines(1)));
    let why = board.set_pieces(vec![list("a"), list("a")]).unwrap_err();
    assert_eq!(why, "two pieces have the id `a`");
    assert!(board.set_pieces(vec![list("a.b")]).is_err());
    assert!(board.set_pieces(vec![list("")]).is_err());

    let source = lines(1);
    let list = |id: &str| Piece::List(selecting(id, &source));
    let why = board.set_pieces(vec![list("a"), list("b")]).unwrap_err();
    assert_eq!(why, "the lists `a` and `b` show one source: give each a list of its own");
}

#[test]
fn a_list_goes_to_an_item_without_taking_the_keys() {
    let reveal = |list: &str, index| RowsInput::Reveal { list: list.into(), index };
    let mut fields = map(json!({ "follow": true }));
    let log = List {
        top: Some("top".into()),
        follow: Some("follow".into()),
        ..List::new("log", lines(20) as _)
    };
    let pieces = vec![
        Piece::List(List { height: Some(2), ..selecting("text", &lines(9)) }),
        Piece::List(List { height: Some(2), ..log }),
    ];
    let mut board = board(pieces, &mut fields);
    assert_eq!((&fields["selected"], &fields["top"]), (&json!(1), &json!(19)));
    let mut go = |input, fields: &mut JsonMap| {
        let outcome = board.input(input, &Bindings::default(), fields).unwrap();
        board.settle(fields);
        (outcome, board.focus().map(str::to_string))
    };
    let done = (Outcome::Done, Some("text".to_string()));
    assert_eq!(go(reveal("log", 6), &mut fields), done);
    assert_eq!((&fields["top"], &fields["follow"]), (&json!(7), &json!(false)));
    assert_eq!(go(reveal("text", 4), &mut fields), done);
    assert_eq!(fields["selected"], 5);
    go(reveal("text", 100), &mut fields);
    assert_eq!(fields["selected"], 9, "the list may have become shorter");
    assert_eq!(go(reveal("gone", 1), &mut fields).0, Outcome::Ignored);
}

/// Lines that take two rows each in a pane of [`SIZE`], and a last one that takes one.
fn long_lines(count: usize) -> Arc<MemoryList> {
    let log = lines(0);
    log.set((1..=count).map(|line| long_line(line, line == count)).collect()).unwrap();
    log
}

fn long_line(line: usize, is_short: bool) -> JsonMap {
    let more = if is_short { "" } else { ", which needs two rows" };
    map(json!({ "text": format!("line {line}{more}") }))
}

#[test]
fn the_end_of_a_list_that_wraps_can_be_reached() {
    let mut fields = map(json!({ "top": 1 }));
    let source: Arc<dyn ListSource> = long_lines(9);
    let list = List { top: Some("top".into()), wrap: true, ..List::new("text", source) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    press(&mut board, "shift+g", &mut fields);
    let end = ["line 8, which needs ", "two rows", "line 9", ""];
    assert_eq!(screen(&mut board, &mut fields), end);
    assert_eq!(fields["top"], 8, "the first item on screen");
    press(&mut board, "j", &mut fields);
    assert_eq!(screen(&mut board, &mut fields), end);
    assert_eq!(fields["top"], 8);
    press(&mut board, "k", &mut fields);
    assert_eq!(screen(&mut board, &mut fields)[0], "line 7, which needs ");
    assert_eq!(fields["top"], 7);
    for _ in 0..3 {
        press(&mut board, "j", &mut fields);
        screen(&mut board, &mut fields);
    }
    assert_eq!(fields["top"], 8, "an item at a time gets there too");
}

#[test]
fn a_list_that_wraps_follows_to_its_last_row() {
    let log = long_lines(9);
    let mut fields = map(json!({ "following": true }));
    let source: Arc<dyn ListSource> = Arc::clone(&log) as _;
    let list = List { follow: Some("following".into()), wrap: true, ..List::new("log", source) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    assert_eq!(screen(&mut board, &mut fields)[2], "line 9");
    log.append(vec![long_line(10, false)]).unwrap();
    board.settle(&mut fields);
    assert_eq!(screen(&mut board, &mut fields)[..2], ["line 9", "line 10, which needs"]);
    press(&mut board, "j", &mut fields);
    assert_eq!(fields["following"], true, "it is at its end already");
    press(&mut board, "k", &mut fields);
    assert_eq!(fields["following"], false);
    assert_eq!(screen(&mut board, &mut fields)[0], "line 8, which needs ");
}

#[test]
fn a_page_of_a_list_that_wraps_leaves_out_no_item() {
    let mut fields = map(json!({ "top": 1 }));
    let source: Arc<dyn ListSource> = long_lines(30);
    let list = List { top: Some("top".into()), wrap: true, ..List::new("text", source) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    screen(&mut board, &mut fields);
    press(&mut board, "pagedown", &mut fields);
    assert_eq!(screen(&mut board, &mut fields)[0], "line 3, which needs ", "two of them fit");
}

#[test]
fn a_page_is_one_item_where_only_one_fits() {
    let mut fields = JsonMap::new();
    let list = List { wrap: true, ..selecting("text", &long_lines(9)) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    board.resize(Size { rows: 2, ..SIZE });
    board.settle(&mut fields);
    screen(&mut board, &mut fields);
    press(&mut board, "pagedown", &mut fields);
    assert_eq!(fields["selected"], 2);
    press(&mut board, "ctrl+d", &mut fields);
    assert_eq!(fields["selected"], 3);
}

/// Draws and settles until no field changes, as a pane does, and says which rows it has then.
fn steady(board: &mut Board, fields: &mut JsonMap) -> Vec<String> {
    for _ in 0..4 {
        let before = fields.clone();
        board.settle(fields);
        if *fields != before {
            continue;
        }
        let rows = screen(board, fields);
        if *fields == before {
            return rows;
        }
    }
    panic!("the fields keep changing: {fields:?}");
}

#[test]
fn a_list_that_wraps_settles_wherever_its_selected_item_is() {
    for rows in 1..=7 {
        let mut fields = JsonMap::new();
        let source = lines(0);
        source.set((1..=3).map(|line| long_line(line, false)).collect()).unwrap();
        let list = List { wrap: true, top: Some("top".into()), ..selecting("text", &source) };
        let mut board = board(vec![Piece::List(list)], &mut fields);
        board.resize(Size { rows, ..SIZE });
        for (chord, last) in [("down", 3), ("up", 1)] {
            for _ in 0..4 {
                press(&mut board, chord, &mut fields);
                let screen = steady(&mut board, &mut fields);
                let selected = format!(">line {}", fields["selected"]);
                assert!(screen.iter().any(|row| row.starts_with(&selected)), "{rows}: {screen:?}");
            }
            assert_eq!(fields["selected"], last);
        }
        assert_eq!(fields["top"], 1);
    }
}

#[test]
fn a_list_that_wraps_and_selects_has_no_empty_rows_while_items_are_above() {
    let mut fields = map(json!({ "selected": 9, "top": 9 }));
    let list = List { wrap: true, top: Some("top".into()), ..selecting("text", &long_lines(9)) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    let end = ["line 8, which needs ", "two rows", ">line 9", ""];
    assert_eq!(steady(&mut board, &mut fields), end);
    assert_eq!(fields["top"], 8);
}

#[test]
fn the_wheel_reaches_both_ends_of_a_list_that_wraps_and_selects() {
    let mut fields = map(json!({ "selected": 9, "following": true }));
    let list =
        List { wrap: true, follow: Some("following".into()), ..selecting("text", &long_lines(9)) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    steady(&mut board, &mut fields);
    let mut wheel = |rows| {
        let input = RowsInput::Wheel { piece: "text".into(), rows };
        board.input(input, &Bindings::default(), &mut fields).unwrap();
        let first = steady(&mut board, &mut fields).remove(0);
        (first, fields["selected"].clone(), fields["following"].clone())
    };
    assert_eq!(wheel(-1), ("line 7, which needs ".into(), json!(8), json!(false)));
    for _ in 0..6 {
        wheel(-1);
    }
    assert_eq!(wheel(-1), ("line 1, which needs ".into(), json!(2), json!(false)));
    assert_eq!(wheel(1), (">line 2, which needs ".into(), json!(2), json!(false)));
    assert_eq!(wheel(50), (">line 8, which needs ".into(), json!(8), json!(false)));
}

#[test]
fn a_turn_of_the_wheel_selects_nothing_until_the_rows_say_what_fits() {
    let mut fields = map(json!({ "selected": 9 }));
    let list = List { wrap: true, ..selecting("text", &long_lines(9)) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    steady(&mut board, &mut fields);
    let wheel = RowsInput::Wheel { piece: "text".into(), rows: -6 };
    board.input(wheel, &Bindings::default(), &mut fields).unwrap();
    board.settle(&mut fields);
    assert_eq!(fields["selected"], 9);
    assert_eq!(steady(&mut board, &mut fields)[0], "line 2, which needs ");
    assert_eq!(fields["selected"], 3);
}

/// A list of `line 1` to `line 100` that wraps, in three rows, whose answers the test lets through.
fn wrapping(list: List) -> (Arc<Slow>, Board, JsonMap) {
    let lines = lines(100);
    let slow = Arc::new(Slow { shown: Mutex::new(lines.shown()), list: lines });
    let source: Arc<dyn ListSource> = Arc::clone(&slow) as _;
    let mut fields = JsonMap::new();
    let mut board = Board::new(Size { rows: 3, ..SIZE }, one_cell_each);
    board.set_pieces(vec![Piece::List(List { source, wrap: true, ..list })]).unwrap();
    board.settle(&mut fields);
    slow.answer();
    steady(&mut board, &mut fields);
    (slow, board, fields)
}

#[test]
fn the_wheel_waits_for_rows_that_are_not_there_yet() {
    let wheel = |board: &mut Board, fields: &mut JsonMap, rows| {
        let input = RowsInput::Wheel { piece: "text".into(), rows };
        board.input(input, &Bindings::default(), fields).unwrap();
    };
    let (slow, mut board, mut fields) = wrapping(selecting("text", &lines(0)));
    let before = [">line 1", "line 2", "line 3"];
    wheel(&mut board, &mut fields, 30);
    wheel(&mut board, &mut fields, 20);
    assert_eq!(steady(&mut board, &mut fields), before);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(1), true));
    slow.answer();
    assert_eq!(steady(&mut board, &mut fields), [">line 51", "line 52", "line 53"]);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(51), false));

    slow.answer();
    wheel(&mut board, &mut fields, -40);
    let failed = Shown { state: State::Failed("no".into()), ..(*slow.shown()).clone() };
    *slow.shown.lock().unwrap() = Arc::new(failed);
    steady(&mut board, &mut fields);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(51), false));
}

#[test]
fn the_wheel_takes_no_list_further_that_wraps_no_longer() {
    let (slow, mut board, mut fields) = wrapping(selecting("text", &lines(0)));
    let input = RowsInput::Wheel { piece: "text".into(), rows: 50 };
    board.input(input, &Bindings::default(), &mut fields).unwrap();
    let source: Arc<dyn ListSource> = Arc::clone(&slow) as _;
    board.set_pieces(vec![Piece::List(List { source, ..selecting("text", &lines(0)) })]).unwrap();
    board.settle(&mut fields);
    slow.answer();
    assert_eq!(steady(&mut board, &mut fields), [">line 1", "line 2", "line 3"]);
    assert_eq!((&fields["selected"], board.is_moving()), (&json!(1), false));
}

#[test]
fn a_place_that_the_type_sets_stays_until_its_rows_are_there() {
    let list = List { top: Some("top".into()), ..List::new("text", lines(0) as _) };
    let (slow, mut board, mut fields) = wrapping(list);
    assert_eq!(fields["top"], 1);
    fields.insert("top".into(), json!(80));
    steady(&mut board, &mut fields);
    assert_eq!(fields["top"], 80);
    slow.answer();
    assert_eq!(steady(&mut board, &mut fields)[0], "line 80");
    assert_eq!(fields["top"], 80);
}

#[test]
fn what_a_list_says_is_whole_in_a_narrow_pane() {
    let mut fields = JsonMap::new();
    let list =
        List { empty: Some("Nobody has printed anything".into()), ..List::new("log", lines(0)) };
    let mut empty = board(vec![Piece::List(list)], &mut fields);
    let said = ["Nobody has printed a", "nything", "", ""];
    assert_eq!(screen(&mut empty, &mut fields), said);

    let list = lines(9);
    list.ask(Asked { count: 9, ..Asked::default() });
    let failed = State::Failed("The file is not there any more".into());
    let shown = Arc::new(Shown { state: failed, ..(*list.shown()).clone() });
    let source: Arc<dyn ListSource> = Arc::new(Slow { shown: Mutex::new(shown), list });
    let mut failed = board(vec![Piece::List(List::new("log", source))], &mut fields);
    let said = ["line 1", "line 2", "The file is not ther", "e any more"];
    assert_eq!(screen(&mut failed, &mut fields), said, "below the items there were");
}
