use serde_json::json;

use super::*;
use crate::memory::{ListOf, MemoryList};

const SIZE: Size = Size { cols: 20, rows: 4 };

fn map(value: Json) -> JsonMap {
    serde_json::from_value(value).unwrap()
}

/// A list of `count` lines, each `line 1` and so on.
fn lines(count: usize) -> Arc<MemoryList> {
    let lines = MemoryList::new(ListOf { text: Some("text".into()), ..ListOf::default() });
    let values = (1..=count).map(|line| map(json!({ "text": format!("line {line}") })));
    lines.set(values.collect()).unwrap();
    Arc::new(lines)
}

fn paths(paths: &[&str]) -> Arc<MemoryList> {
    let files = MemoryList::new(ListOf { key: Some("path".into()), ..ListOf::default() });
    files.set(paths.iter().map(|path| map(json!({ "path": path }))).collect()).unwrap();
    Arc::new(files)
}

fn selecting(id: &str, source: &Arc<MemoryList>) -> List {
    let source: Arc<dyn ListSource> = Arc::clone(source) as _;
    List { selected: Some("selected".into()), ..List::new(id, source) }
}

/// A board with these pieces, settled.
fn board(pieces: Vec<Piece>, fields: &mut JsonMap) -> Board {
    let mut board = Board::new(SIZE);
    board.set_pieces(pieces).unwrap();
    board.settle(fields);
    board
}

fn press(board: &mut Board, chord: &str, fields: &mut JsonMap) -> Outcome {
    let press = KeyPress { chord: chord.into(), text: None };
    board.input(RowsInput::Key(press), &|_| Bound::No, fields).unwrap()
}

/// Each row's text, with `>` before the selected one.
fn screen(board: &Board, fields: &JsonMap) -> Vec<String> {
    let wanted = board.wanted();
    let made = wanted.iter().map(|wanted| match &wanted.item {
        Item::Given { value, .. } => {
            Row::plain(value.values().next().and_then(Json::as_str).unwrap_or_default())
        }
        other => panic!("{other:?} is not in a list in memory"),
    });
    let made = made.collect();
    let frame = board.frame(fields, wanted, made);
    let text = |row: &FrameRow| {
        let spans = row.row.spans.iter().map(|span| span.text.as_str());
        format!("{}{}", if row.selected { ">" } else { "" }, spans.collect::<String>())
    };
    frame.rows.iter().map(text).collect()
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
    assert_eq!(screen(&board, &fields), ["line 2", "line 3", "line 4", ">line 5"]);
    press(&mut board, "k", &mut fields);
    assert_eq!(screen(&board, &fields), ["line 2", "line 3", ">line 4", "line 5"]);
    press(&mut board, "ctrl+d", &mut fields);
    assert_eq!(fields["selected"], 6);
    press(&mut board, "G", &mut fields);
    press(&mut board, "down", &mut fields);
    assert_eq!(fields["selected"], 9);
    press(&mut board, "g", &mut fields);
    assert_eq!(fields["selected"], 1);

    fields.insert("selected".into(), json!(8));
    board.settle(&mut fields);
    assert_eq!(screen(&board, &fields), ["line 5", "line 6", "line 7", ">line 8"]);
}

#[test]
fn an_item_far_outside_what_was_read_is_reached() {
    let mut fields = map(json!({ "selected": 5000 }));
    let mut board = board(vec![Piece::List(selecting("text", &lines(9000)))], &mut fields);
    assert_eq!(screen(&board, &fields)[3], ">line 5000");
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
fn a_list_that_is_still_loading_leaves_its_field_alone() {
    let files = Arc::new(MemoryList::new(ListOf { key: Some("path".into()), ..ListOf::default() }));
    let mut fields = map(json!({ "selected": "b" }));
    let mut board = board(vec![Piece::List(selecting("files", &files))], &mut fields);
    assert_eq!(fields["selected"], "b");
    assert_eq!(screen(&board, &fields), ["Loading", "", "", ""]);
    press(&mut board, "down", &mut fields);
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
    press(&mut board, "G", &mut fields);
    assert_eq!((&fields["selected"], &fields["following"]), (&json!(8), &json!(true)));
}

#[test]
fn the_selected_item_stays_on_its_row_while_older_ones_go() {
    let log = MemoryList::new(ListOf { max_items: Some(8), ..ListOf::default() });
    let log = Arc::new(log);
    let line = |line: i32| map(json!({ "text": format!("line {line}") }));
    log.set((1..=8).map(line).collect()).unwrap();
    let mut fields = map(json!({ "selected": 6 }));
    let mut board = board(vec![Piece::List(selecting("log", &log))], &mut fields);
    press(&mut board, "k", &mut fields);
    let before = screen(&board, &fields);
    log.append(vec![line(9), line(10)]).unwrap();
    board.settle(&mut fields);
    assert_eq!(screen(&board, &fields), before);
}

#[test]
fn a_list_that_selects_nothing_scrolls_and_stops_with_its_last_item_at_the_bottom() {
    let mut fields = map(json!({ "top": 3 }));
    let source: Arc<dyn ListSource> = lines(9);
    let list = List { top: Some("top".into()), ..List::new("text", source) };
    let mut board = board(vec![Piece::List(list)], &mut fields);
    assert_eq!(screen(&board, &fields), ["line 3", "line 4", "line 5", "line 6"]);
    press(&mut board, "down", &mut fields);
    assert_eq!(fields["top"], 4);
    press(&mut board, "G", &mut fields);
    assert_eq!(fields["top"], 6);
}

#[test]
fn a_list_with_no_fields_at_all_still_scrolls() {
    let mut fields = JsonMap::new();
    let source: Arc<dyn ListSource> = lines(9);
    let mut board = board(vec![Piece::List(List::new("text", source))], &mut fields);
    press(&mut board, "down", &mut fields);
    assert_eq!(screen(&board, &fields)[0], "line 2");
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
    press(&mut board, "G", &mut fields);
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
    assert_eq!(screen(&board, &fields), ["Files", ">line 1", "line 2", "line 1"]);
    assert_eq!(board.focus(), Some("one"));
    press(&mut board, "tab", &mut fields);
    press(&mut board, "down", &mut fields);
    assert_eq!(screen(&board, &fields), ["Files", ">line 1", "line 2", "line 2"]);
    board.command("one.down", &mut fields).unwrap();
    assert_eq!(fields["selected"], 2);
    let why = board.command("three.down", &mut fields).unwrap_err();
    assert_eq!(why, "there is no list `three`");
    assert!(board.command("fly", &mut fields).unwrap_err().contains("no command `fly`, only down"));
}

#[test]
fn an_input_with_the_keys_takes_text_and_leaves_the_other_keys() {
    let input = Input { id: "box".into(), field: "text".into(), prompt: vec![Span::plain("> ")] };
    let mut fields = JsonMap::new();
    let mut board = board(vec![Piece::Input(input)], &mut fields);
    let mut give = |input| board.input(input, &|_| Bound::Function, &mut fields).unwrap();
    let key = |chord: &str, text: Option<&str>| {
        RowsInput::Key(KeyPress { chord: chord.into(), text: text.map(str::to_string) })
    };
    assert_eq!(give(key("h", Some("h"))), Outcome::Done);
    give(RowsInput::Text("é".into()));
    give(RowsInput::Paste("one\r\ntwo\t!".into()));
    give(key("backspace", None));
    let submitted = Outcome::Submit { id: "box".into(), text: "héone two".into() };
    assert_eq!(give(key("enter", None)), submitted);
    assert_eq!(give(key("ctrl+s", None)), Outcome::Run { chord: "ctrl+s".into() });
    let frame = board.frame(&fields, Vec::new(), Vec::new());
    assert_eq!(frame.cursor, Some(Cursor { row: 0, at_byte: "> héone two".len() }));
}

#[test]
fn a_types_own_key_goes_before_the_ones_every_list_has() {
    let mut fields = JsonMap::new();
    let mut board = board(vec![Piece::List(selecting("text", &lines(9)))], &mut fields);
    let bound = |chord: &str| match chord {
        "j" => Bound::Function,
        "x" => Bound::Command("bottom".into()),
        "y" => Bound::Command("flip".into()),
        _ => Bound::No,
    };
    let mut give = |chord: &str| {
        let press = KeyPress { chord: chord.into(), text: None };
        board.input(RowsInput::Key(press), &bound, &mut fields)
    };
    assert_eq!(give("j"), Ok(Outcome::Run { chord: "j".into() }));
    assert_eq!(give("x"), Ok(Outcome::Done));
    assert_eq!(give("q"), Ok(Outcome::Ignored));
    assert!(give("y").is_err());
    assert_eq!(fields["selected"], 9);
}

#[test]
fn a_copy_put_back_undoes_a_step() {
    let mut fields = JsonMap::new();
    let mut board = board(vec![Piece::List(selecting("text", &lines(9)))], &mut fields);
    let before = (board.clone(), fields.clone());
    press(&mut board, "G", &mut fields);
    (board, fields) = before;
    board.settle(&mut fields);
    assert_eq!(screen(&board, &fields), [">line 1", "line 2", "line 3", "line 4"]);
}

#[test]
fn pieces_that_could_not_be_told_apart_are_refused() {
    let mut board = Board::new(SIZE);
    let list = |id: &str| Piece::List(selecting(id, &lines(1)));
    let why = board.set_pieces(vec![list("a"), list("a")]).unwrap_err();
    assert_eq!(why, "two pieces have the id `a`");
    assert!(board.set_pieces(vec![list("a.b")]).is_err());
    assert!(board.set_pieces(vec![list("")]).is_err());
}
