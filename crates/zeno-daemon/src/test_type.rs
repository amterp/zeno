//! Types written here, for tests of what every type relies on.
//!
//! Only in a debug build started with [`WANTED`] set, so nobody can open one.

mod list;
mod on_screen;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock, Weak};

use serde_json::Value as Json;
use zeno_core::file_ref::{FileKind, FileRef};
use zeno_core::overlay::Tone;
use zeno_core::pane_type::Content;
use zeno_core::plugin_prompt::{Confirm, Pick, PluginAsks, PluginReply};
use zeno_lua::command::{Param, ParamType};
use zeno_lua::declaration::{Declaration, Event, Method};
use zeno_lua::host::{PaneAnswer, PluginId};
use zeno_lua::loader::Layer;
use zeno_lua::prompt::{Asks, Prompt};
use zeno_rows::{Frame, Row};

use crate::pane_types::{PaneType, TypeIdentity};
use crate::pane_view::{
    Answer, Behavior, Call, CallEnd, Code, Emitted, JsonMap, Sink as _, Told, Update, ViewHandle,
};
use crate::session::Shared;

/// Set in the environment of a daemon that is to know the types: a debug build's, or one with the
/// feature `test-types`. Set to one of [`COPIES`], it also makes every shell that names no type one
/// of that type, or every canvas.
const WANTED: &str = "ZENO_DAEMON_TEST_TYPES";

const COPIED_TERMINAL: &str = "test.terminal";
const COPIED_CANVAS: &str = "test.canvas";

/// A built-in type over again: here, and in a plugin the test gives the daemon.
const COPIES: [(Content, &str); 4] = [
    (Content::Shell, COPIED_TERMINAL),
    (Content::Shell, "copy.terminal"),
    (Content::Web, COPIED_CANVAS),
    (Content::Web, "copy.canvas"),
];

pub(crate) fn wanted() -> Vec<PaneType> {
    if said().is_none() {
        return Vec::new();
    }
    vec![
        one_row(),
        list::list(),
        on_screen::on_screen(),
        counter(),
        shell_with_keys(),
        plain(COPIED_TERMINAL, Content::Shell),
        plain(COPIED_CANVAS, Content::Web),
        asks(),
    ]
}

/// Lets `test.asks` reach the daemon it runs in.
pub(crate) fn start(shared: &Arc<Shared>) {
    let _ = SHARED.set(Arc::downgrade(shared));
}

static SHARED: OnceLock<Weak<Shared>> = OnceLock::new();

/// The type of a pane that holds `content` and is made with none, when that is not the built-in
/// one.
pub(crate) fn unnamed(content: Content) -> Option<&'static str> {
    let said = said()?;
    COPIES
        .into_iter()
        .find(|(holds, copy)| *holds == content && said == *copy)
        .map(|(_, copy)| copy)
}

fn said() -> Option<std::ffi::OsString> {
    let has_them = cfg!(any(debug_assertions, feature = "test-types"));
    has_them.then(|| std::env::var_os(WANTED)).flatten()
}

fn param(name: &str, kind: ParamType) -> Param {
    Param {
        name: name.into(),
        kind,
        values: Vec::new(),
        required: true,
        default: None,
        help: String::new(),
        repeatable: false,
        variadic: false,
    }
}

fn test_type(name: &str, declaration: Declaration, run: Run) -> PaneType {
    PaneType {
        identity: TypeIdentity { name: name.into(), source: "local".into() },
        declaration,
        code: Some(Arc::new(OnAThread(run))),
        first_command: None,
        broken: None,
    }
}

/// What a type does with what it is told, on a thread of its own.
type Run = fn(&Receiver<Told>, &ViewHandle);

#[derive(Debug)]
struct OnAThread(Run);

#[derive(Debug)]
struct Running(Sender<Told>);

impl Code for OnAThread {
    fn start(&self, pane: &str, view: ViewHandle) -> Result<Arc<dyn Behavior>, String> {
        let (told, hears) = channel();
        let run = self.0;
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

/// `test.row`: one row that says its argument and how many times its code was started, which it
/// keeps in a field, as it does the file `root` it may be made with. Made with the argument
/// `broken`, it fails, and draws once it is resized.
fn one_row() -> PaneType {
    let root = Param { required: false, ..param("root", ParamType::File) };
    let args = vec![param("text", ParamType::String), root];
    let declaration = Declaration { args, ..Declaration::plain(Content::Rows) };
    test_type("test.row", declaration, run_row)
}

fn run_row(hears: &Receiver<Told>, view: &ViewHandle) {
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
            Told::Closing { .. } => return,
            Told::Input(queued) => queued.ignored(),
            Told::Key { .. }
            | Told::Drop { .. }
            | Told::Focused
            | Told::SourceChanged
            | Told::OnScreen(_)
            | Told::Call { .. }
            | Told::CancelCall { .. } => {}
        }
    }
}

fn drawn(args: &JsonMap, mut fields: JsonMap) -> Update {
    let text = argument(args);
    let opens = add_one(&mut fields, "opens");
    if let Some(root) = args.get("root") {
        fields.insert("root".into(), root.clone());
    }
    Update {
        fields: Some(fields),
        frame: Some(Frame::from(vec![Row::plain(format!("{text}, opened {opens}"))])),
        title: Some(text.to_string()),
        ..Update::default()
    }
}

/// `test.counter`: a shell whose methods change and tell of a count. `hold` does not end until
/// `release` is called or it is canceled, `tell` tells of the count many times at once, and `files`
/// returns the files it is given.
fn counter() -> PaneType {
    let method = |name: &str, args| Method { name: name.into(), args };
    let by = Param { required: false, default: Some(1.into()), ..param("by", ParamType::Int) };
    let count = || param("count", ParamType::Int);
    let declaration = Declaration {
        fields: vec![count()],
        methods: vec![
            method("add", vec![by]),
            method("fail", vec![param("message", ParamType::String)]),
            method("hold", Vec::new()),
            method("release", Vec::new()),
            method("tell", vec![param("times", ParamType::Int)]),
            method("files", vec![Param { repeatable: true, ..param("files", ParamType::File) }]),
        ],
        events: vec![Event { name: "added".into(), fields: vec![count()] }],
        ..Declaration::plain(Content::Shell)
    };
    test_type("test.counter", declaration, run_counter)
}

fn run_counter(hears: &Receiver<Told>, view: &ViewHandle) {
    let mut count = 0;
    let mut holding = Vec::new();
    for told in hears {
        let update = match told {
            Told::Open { fields, .. } => {
                count = fields.get("count").and_then(Json::as_i64).unwrap_or(0);
                Update { fields: Some(counted(count)), ..Update::default() }
            }
            Told::Call { id, call: Call { method, args, .. } } => match method.as_str() {
                "add" => {
                    count += args.get("by").and_then(Json::as_i64).unwrap_or(0);
                    Update {
                        fields: Some(counted(count)),
                        events: vec![Emitted { name: "added".into(), value: counted(count) }],
                        answers: vec![Answer { id, end: CallEnd::Done(count.into()) }],
                        ..Update::default()
                    }
                }
                "tell" => {
                    let times = args.get("times").and_then(Json::as_u64).unwrap_or(0);
                    let told = |_| Emitted { name: "added".into(), value: counted(count) };
                    Update {
                        events: (0..times).map(told).collect(),
                        answers: vec![Answer { id, end: CallEnd::Done(count.into()) }],
                        ..Update::default()
                    }
                }
                "files" => {
                    let files = args.get("files").cloned().unwrap_or_default();
                    Update {
                        answers: vec![Answer { id, end: CallEnd::Done(files) }],
                        ..Update::default()
                    }
                }
                "hold" => {
                    holding.push(id);
                    continue;
                }
                "release" => {
                    let released = std::mem::take(&mut holding).into_iter().chain([id]);
                    let end = |id| Answer { id, end: CallEnd::Done(count.into()) };
                    Update { answers: released.map(end).collect(), ..Update::default() }
                }
                _ => {
                    let why = args.get("message").and_then(Json::as_str).unwrap_or_default();
                    refused(id, why)
                }
            },
            Told::CancelCall { id } => {
                holding.retain(|held| *held != id);
                refused(id, "Canceled.")
            }
            Told::Key { .. }
            | Told::Input(_)
            | Told::Focused
            | Told::SourceChanged
            | Told::OnScreen(_)
            | Told::Drop { .. }
            | Told::Resized(_) => continue,
            Told::Closing { .. } => return,
        };
        view.update(update);
    }
}

fn counted(count: i64) -> JsonMap {
    JsonMap::from_iter([("count".to_string(), count.into())])
}

fn refused(id: u64, why: &str) -> Update {
    Update { answers: vec![Answer { id, end: CallEnd::Refused(why.into()) }], ..Update::default() }
}

/// `test.shell`'s keys. The first tells how many times it was pressed, which the type keeps in a
/// field, and how many times its code was started. The second makes the type fail, and the third
/// keeps it busy until it is started again.
const COUNT: &str = "cmd+j";
const FAIL: &str = "cmd+shift+f";
const HANG: &str = "cmd+shift+h";

/// `test.shell`: a shell with [`COUNT`], [`FAIL`] and [`HANG`], which says what files it took. Made
/// with the argument `broken`, it fails as it opens.
fn shell_with_keys() -> PaneType {
    let declaration = Declaration {
        args: vec![Param { required: false, ..param("text", ParamType::String) }],
        keys: [COUNT, FAIL, HANG].map(String::from).to_vec(),
        takes_drops: true,
        ..Declaration::plain(Content::Shell)
    };
    test_type("test.shell", declaration, take_keys)
}

fn take_keys(hears: &Receiver<Told>, view: &ViewHandle) {
    let mut fields = JsonMap::new();
    let mut opens = 0;
    for told in hears {
        match told {
            Told::Open { args, fields: saved, .. } => {
                fields = saved;
                opens = add_one(&mut fields, "opens");
                view.update(Update { fields: Some(fields.clone()), ..Update::default() });
                if argument(&args) == "broken" {
                    view.failed("Broken on purpose.".to_string());
                }
            }
            Told::Key { chord, .. } if chord == COUNT => {
                let pressed = add_one(&mut fields, "pressed");
                let notice = Some(format!("pressed {pressed}, opened {opens}"));
                view.update(Update { fields: Some(fields.clone()), notice, ..Update::default() });
            }
            Told::Key { chord, .. } if chord == FAIL => {
                view.failed("Failed on purpose.".to_string());
            }
            Told::Key { chord, .. } if chord == HANG => {
                while view.update(Update::default()) {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            Told::Drop { files, .. } => {
                let notice = Some(format!("took {}", places(&files)));
                view.update(Update { notice, ..Update::default() });
            }
            Told::Key { .. }
            | Told::Input(_)
            | Told::Focused
            | Told::SourceChanged
            | Told::OnScreen(_)
            | Told::Resized(_)
            | Told::Call { .. }
            | Told::CancelCall { .. } => {}
            Told::Closing { .. } => return,
        }
    }
}

/// Each file with its machine's name and its kind.
fn places(files: &[FileRef]) -> String {
    let place = |file: &FileRef| {
        let kind = file.kind.map_or("unknown", FileKind::as_str);
        format!("{kind} {}:{}", file.machine, file.path)
    };
    files.iter().map(place).collect::<Vec<_>>().join(", ")
}

fn argument(args: &JsonMap) -> &str {
    args.get("text").and_then(Json::as_str).unwrap_or_default()
}

/// Adds one to a count kept in `fields`, and returns it.
fn add_one(fields: &mut JsonMap, name: &str) -> u64 {
    let count = fields.get(name).and_then(Json::as_u64).unwrap_or(0) + 1;
    fields.insert(name.into(), count.into());
    count
}

/// The built-in type that holds `content` over again, as a plugin would write it.
fn plain(name: &'static str, content: Content) -> PaneType {
    test_type(name, Declaration::plain(content), |hears, _| {
        hears.iter().find(|told| matches!(told, Told::Closing { .. }));
    })
}

/// `test.asks`: a shell whose methods `pick`, `input` and `confirm` ask the person, and return
/// their answer, or why there is none.
fn asks() -> PaneType {
    let title = || vec![param("title", ParamType::String)];
    let methods =
        ["pick", "input", "confirm"].map(|name| Method { name: name.into(), args: title() });
    let declaration =
        Declaration { methods: methods.to_vec(), ..Declaration::plain(Content::Shell) };
    test_type("test.asks", declaration, ask)
}

fn ask(hears: &Receiver<Told>, view: &ViewHandle) {
    static NEXT: AtomicU64 = AtomicU64::new(1 << 40);
    let Some(shared) = SHARED.get().and_then(Weak::upgrade) else { return };
    let mut open = HashMap::new();
    for told in hears {
        match told {
            Told::Call { id: call, call: Call { method, args, .. } } => {
                let title =
                    args.get("title").and_then(Json::as_str).unwrap_or_default().to_string();
                let kind = match method.as_str() {
                    "pick" => PluginAsks::Pick(Pick::one_of(["red", "blue"].map(String::from))),
                    "input" => PluginAsks::Input { placeholder: "a name".into() },
                    _ => PluginAsks::Confirm(Confirm {
                        markdown: None,
                        label: "Go on".into(),
                        tone: Tone::Neutral,
                        type_to_confirm: None,
                    }),
                };
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                open.insert(call, id);
                let prompt = Prompt {
                    id,
                    plugin: PluginId::new("test").expect("a plugin's name"),
                    layer: Layer::Local,
                    asks: Asks { title, kind },
                };
                let pane = view.pane();
                let view = view.clone();
                let answered = Box::new(move |answer| {
                    let said: Json = match answer {
                        PaneAnswer::Given(PluginReply::Text(text)) => text.into(),
                        PaneAnswer::Given(PluginReply::Picked(ids)) => ids.into(),
                        PaneAnswer::Given(PluginReply::Confirmed { .. }) => true.into(),
                        PaneAnswer::Nothing => "nothing".into(),
                        PaneAnswer::NoWindow => "no window".into(),
                    };
                    let answers = vec![Answer { id: call, end: CallEnd::Done(said) }];
                    view.update(Update { answers, ..Update::default() });
                });
                shared.lock().ask_in_pane(&pane, prompt, answered, || true);
            }
            Told::CancelCall { id } => {
                if let Some(question) = open.remove(&id) {
                    shared.lock().withdraw_question(question);
                }
                view.update(refused(id, "Canceled."));
            }
            Told::Closing { .. } => {
                let mut session = shared.lock();
                for question in open.into_values() {
                    session.withdraw_question(question);
                }
                return;
            }
            Told::Open { .. }
            | Told::Key { .. }
            | Told::Drop { .. }
            | Told::Input(_)
            | Told::Focused
            | Told::SourceChanged
            | Told::OnScreen(_)
            | Told::Resized(_) => {}
        }
    }
}
