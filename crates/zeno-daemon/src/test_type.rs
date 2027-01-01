//! A type that holds rows, for tests of what every such type relies on.
//!
//! Only in a debug build started with [`WANTED`] set, so nobody can open one.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use serde_json::Value as Json;
use zeno_core::pane_type::Content;
use zeno_lua::command::{Param, ParamType};
use zeno_lua::declaration::Declaration;

use crate::pane_types::{PaneType, TypeIdentity};
use crate::pane_view::{Behavior, Code, JsonMap, Told, Update, ViewHandle};
use crate::rows::Row;

/// Set in the environment of a debug build's daemon that is to know the type.
const WANTED: &str = "ZENO_DAEMON_TEST_TYPES";

/// `test.row`: one row that says its argument and how many times its code was started, which it
/// keeps in a field. Made with the argument `broken`, it fails, and draws once it is resized.
pub(crate) fn wanted() -> Option<PaneType> {
    if !cfg!(debug_assertions) || std::env::var_os(WANTED).is_none() {
        return None;
    }
    let text = Param {
        name: "text".into(),
        kind: ParamType::String,
        values: Vec::new(),
        required: true,
        default: None,
        help: "What the row says".into(),
        repeatable: false,
        variadic: false,
    };
    Some(PaneType {
        identity: TypeIdentity { name: "test.row".into(), source: "local".into() },
        declaration: Declaration { args: vec![text], ..Declaration::plain(Content::Rows) },
        code: Some(Arc::new(OneRow)),
    })
}

#[derive(Debug)]
struct OneRow;

#[derive(Debug)]
struct Running(Sender<Told>);

impl Code for OneRow {
    fn start(&self, pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String> {
        let (told, hears) = channel();
        std::thread::Builder::new()
            .name(format!("type {pane}"))
            .spawn(move || run(&hears, &view))
            .map_err(|error| format!("The pane's type could not start: {error}"))?;
        Ok(Arc::new(Running(told)))
    }
}

impl Behavior for Running {
    fn tell(&self, told: Told) {
        let _ = self.0.send(told);
    }
}

fn run(hears: &Receiver<Told>, view: &ViewHandle) {
    let mut row = Update::default();
    for told in hears {
        match told {
            Told::Open { args, fields, .. } => {
                row = drawn(&args, fields);
                if row.title.as_deref() == Some("broken") {
                    view.failed("Broken on purpose.".to_string());
                } else {
                    view.update(row.clone());
                }
            }
            Told::Resized(_) => {
                view.update(row.clone());
            }
            Told::Closing => return,
        }
    }
}

fn drawn(args: &JsonMap, mut fields: JsonMap) -> Update {
    let text = args.get("text").and_then(Json::as_str).unwrap_or_default();
    let opens = fields.get("opens").and_then(Json::as_u64).unwrap_or(0) + 1;
    fields.insert("opens".into(), opens.into());
    Update {
        fields: Some(fields),
        rows: Some(vec![Row::plain(format!("{text}, opened {opens}"))]),
        title: Some(text.to_string()),
        ..Update::default()
    }
}
