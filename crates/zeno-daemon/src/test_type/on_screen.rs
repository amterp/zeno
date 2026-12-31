//! `test.on_screen`: a line with everything its list was told of being on screen, oldest first.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use zeno_core::pane_type::Content;
use zeno_lua::declaration::Declaration;
use zeno_rows::{
    Asked, Board, List, ListOf, ListSource, MemoryList, Paged, Piece, Room, Row, Shown, Size,
    Ticket,
};

use super::test_type;
use crate::pane_types::PaneType;
use crate::pane_view::{JsonMap, Sink as _, Told, Update, ViewHandle};

pub(super) fn on_screen() -> PaneType {
    test_type("test.on_screen", Declaration::plain(Content::Rows), run)
}

/// An empty list that passes on what it is told.
#[derive(Debug)]
struct Overheard {
    list: MemoryList,
    told: Sender<bool>,
}

impl ListSource for Overheard {
    fn ask(&self, asked: Asked) {
        self.list.ask(asked);
    }

    fn shown(&self) -> Arc<Shown> {
        self.list.shown()
    }

    fn reload(&self) {
        self.list.reload();
    }

    fn on_screen(&self, is_on_screen: bool) {
        let _ = self.told.send(is_on_screen);
    }

    fn page(&self, asked: Asked, done: Paged) -> Ticket {
        self.list.page(asked, done)
    }
}

fn run(hears: &Receiver<Told>, view: &ViewHandle) {
    let (told, listens) = channel();
    let list = MemoryList::new(ListOf::default(), Room::default());
    let source: Arc<dyn ListSource> = Arc::new(Overheard { list, told });
    let mut board = Board::new(Size { cols: 0, rows: 0 }, zeno_vt::clusters);
    let mut so_far = Vec::new();
    loop {
        match hears.recv_timeout(Duration::from_millis(5)) {
            Ok(Told::Open { size, .. }) => board.resize(size.expect("rows have a size")),
            Ok(Told::Resized(size)) => board.resize(size),
            Ok(Told::Input(queued)) => {
                queued.ignored();
                continue;
            }
            Err(RecvTimeoutError::Timeout) => match listens.try_recv() {
                Ok(is_on_screen) => so_far.push(is_on_screen),
                Err(_) => continue,
            },
            Ok(Told::Closing) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(_) => continue,
        }
        let pieces = vec![
            Piece::Line(Row::plain(format!("told {so_far:?}"))),
            Piece::List(List::new("items", Arc::clone(&source))),
        ];
        board.set_pieces(pieces).expect("the pieces are right");
        let mut fields = JsonMap::new();
        board.settle(&mut fields);
        let frame = board.frame(&fields, board.wanted(), Vec::new());
        view.update(Update { frame: Some(frame), ..Update::default() });
    }
}
