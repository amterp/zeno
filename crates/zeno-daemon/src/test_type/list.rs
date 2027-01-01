//! `test.list`: a line that counts, an input and a list, which a [`Board`] runs. Its second item
//! stands for the file it is given. It says what files it took, and on which item.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use serde::Deserialize as _;
use serde_json::Value as Json;
use zeno_core::file_ref::FileRef;
use zeno_core::pane_type::Content;
use zeno_lua::command::{Param, ParamType};
use zeno_lua::declaration::Declaration;
use zeno_rows::{
    Bindings, Board, Bound, Color, Dropped, Input, Item, List, ListOf, ListSource, MemoryList,
    NamedColor, Outcome, Piece, Room, Row, RowsInput, Size, Span, Style,
};

use super::{param, places, test_type};
use crate::pane_types::PaneType;
use crate::pane_view::{JsonMap, Sink as _, Told, Update, ViewHandle};

const ITEMS: usize = 10_000;

/// Has the type do nothing until the file `gate` is there.
const WAIT: &str = "w";
/// Fails, as a function of the type's does.
const FAIL: &str = "f";
/// Each stops the type, the second also from the input.
const STOP: [&str; 2] = ["s", "f1"];
/// Tells the person which item is selected.
const TELL: &str = "enter";
/// What the type declares, as one with bindings does. Its filter takes the letters all the same.
const KEYS: [&str; 5] = [WAIT, FAIL, STOP[0], STOP[1], TELL];

pub(super) fn list() -> PaneType {
    let gate = Param { required: false, ..param("gate", ParamType::String) };
    let file = Param { required: false, ..param("file", ParamType::File) };
    let declaration = Declaration {
        args: vec![gate, file],
        fields: vec![
            param("selected", ParamType::Int),
            param("filter", ParamType::String),
            param("note", ParamType::String),
        ],
        keys: KEYS.map(String::from).to_vec(),
        takes_drops: true,
        ..Declaration::plain(Content::Rows)
    };
    test_type("test.list", declaration, |hears, view| {
        if let Ok(Told::Open { args, fields, focus, size, .. }) = hears.recv() {
            let gate = args.get("gate").and_then(Json::as_str).map(PathBuf::from);
            let file = args.get("file").and_then(|file| FileRef::deserialize(file).ok());
            let pane = Pane::new(fields, focus, size.expect("rows have a size"), gate);
            Pane { file, ..pane }.run(hears, view);
        }
    })
}

/// An item with its number in a color of the theme, and a link.
fn item_row(name: &str) -> Row {
    let (word, number) = name.split_once(' ').unwrap_or((name, ""));
    let colors = [
        NamedColor::Red,
        NamedColor::Green,
        NamedColor::Yellow,
        NamedColor::Blue,
        NamedColor::Magenta,
        NamedColor::Cyan,
    ];
    let named = colors[number.bytes().map(usize::from).sum::<usize>() % colors.len()];
    let fg = Some(Color::Theme { named, bright: false });
    let style = Style { fg, ..Style::default() };
    Row {
        spans: vec![Span::plain(format!("{word} ")), Span { style, ..Span::plain(number) }],
        link: Some(format!("https://example.com/{number}")),
        ..Row::default()
    }
}

struct Pane {
    board: Board,
    bindings: Bindings,
    fields: JsonMap,
    source: Arc<MemoryList>,
    gate: Option<PathBuf>,
    file: Option<FileRef>,
    /// How many times the pane got the keyboard.
    focused: usize,
}

impl Pane {
    fn new(fields: JsonMap, focus: Option<String>, size: Size, gate: Option<PathBuf>) -> Pane {
        let source = MemoryList::new(
            ListOf { text: Some("name".into()), ..ListOf::default() },
            Room::default(),
        );
        let item = |at| JsonMap::from_iter([("name".to_string(), format!("item {at}").into())]);
        source.set((1..=ITEMS).map(item).collect()).expect("the items fit");
        let keys = KEYS.map(|key| (key.to_string(), Bound::Function));
        let (bindings, _) = Bindings::read(keys);
        let mut pane = Pane {
            board: Board::new(size, zeno_vt::clusters),
            bindings,
            fields,
            source: Arc::new(source),
            gate,
            file: None,
            focused: 0,
        };
        pane.draw();
        if let Some(focus) = focus {
            pane.board.set_focus(&focus).expect("a piece of its own");
        }
        pane
    }

    fn run(mut self, hears: &Receiver<Told>, view: &ViewHandle) {
        view.update(self.shown(None));
        for told in hears {
            let mut notice = None;
            match &told {
                Told::Input(queued) => {
                    let Some(input) = queued.input().cloned() else { continue };
                    match self.input(input) {
                        Outcome::Ignored => {
                            queued.ignored();
                            continue;
                        }
                        Outcome::Run { chord } if STOP.contains(&chord.as_str()) => {
                            view.failed("Stopped on purpose.".to_string());
                            continue;
                        }
                        Outcome::Run { chord } if chord == FAIL => {
                            notice = Some("Failed on purpose.".to_string());
                        }
                        Outcome::Run { chord } if chord == WAIT => self.wait(),
                        Outcome::Run { .. } => {
                            notice = Some(format!("selected {}", self.fields["selected"]));
                        }
                        Outcome::Submit { text, .. } => notice = Some(format!("submitted {text}")),
                        Outcome::Drop(Dropped { files, item, .. }) => {
                            let onto =
                                item.map_or(Json::from("nothing"), |item| item.key().to_json());
                            notice = Some(format!("took {} on {onto}", places(&files)));
                        }
                        Outcome::Done | Outcome::Cancel { .. } => {}
                    }
                }
                Told::Resized(size) => self.board.resize(*size),
                Told::Focused => {
                    self.focused += 1;
                    self.board.reload();
                }
                Told::Closing { .. } => return,
                Told::Open { .. }
                | Told::Key { .. }
                | Told::Drop { .. }
                | Told::SourceChanged
                | Told::OnScreen(_)
                | Told::Call { .. }
                | Told::CancelCall { .. } => {}
            }
            view.update(self.shown(notice));
        }
    }

    fn input(&mut self, input: RowsInput) -> Outcome {
        self.board.input(input, &self.bindings, &mut self.fields).expect("only functions are bound")
    }

    fn wait(&self) {
        while self.gate.as_ref().is_some_and(|gate| !gate.exists()) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn draw(&mut self) {
        let source: Arc<dyn ListSource> = Arc::clone(&self.source) as _;
        let pieces = vec![
            Piece::Line(Row::plain(format!("focused {}", self.focused))),
            Piece::Input(Input {
                id: "note".into(),
                field: "note".into(),
                prompt: Row::plain("> ").spans,
            }),
            Piece::List(List {
                selected: Some("selected".into()),
                filter: Some("filter".into()),
                ..List::new("items", source)
            }),
        ];
        self.board.set_pieces(pieces).expect("the pieces are right");
        self.board.settle(&mut self.fields).expect("the fields are short");
    }

    fn shown(&mut self, notice: Option<String>) -> Update {
        self.draw();
        let wanted = self.board.wanted();
        let row = |item: &Item| match item {
            Item::Given { value, .. } => {
                let name = value["name"].as_str().unwrap_or_default();
                let file = self.file.clone().filter(|_| name == "item 2");
                Row { file, ..item_row(name) }
            }
            other => panic!("{other:?} is not in a list in memory"),
        };
        let made = wanted.iter().map(|wanted| row(&wanted.item)).collect();
        let frame = self.board.frame(&mut self.fields, wanted, made);
        Update {
            frame: Some(frame.expect("the rows are short")),
            fields: Some(self.fields.clone()),
            focus: self.board.focus().map(str::to_string),
            notice,
            ..Update::default()
        }
    }
}
