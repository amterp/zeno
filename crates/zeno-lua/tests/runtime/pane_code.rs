//! A pane type at work in a pane (`docs/pane-types.md`, sections 4 and 10), with a stand-in for
//! the daemon's side of the pane.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use serde_json::json;
use zeno_core::file_ref::FileRef;
use zeno_core::input::Chord;
use zeno_lua::Limits;
use zeno_lua::host::{Intent, Json, JsonMap};
use zeno_lua::loader::{Layer, PluginSource};
use zeno_lua::pane_code::{Answer, Behavior, CameAt, Ended, Place, Queued, Sink, Told, Update};
use zeno_lua::pane_run::PaneCode;
use zeno_lua::store::MemoryStore;
use zeno_lua::testing::FixturePane;
use zeno_rows::{Frame, LaidRow, RowsInput, Size, one_cell_each};
use zeno_verbs::{Ending, Reason};

use crate::bench::Bench;

/// What the pane holds, as the daemon keeps it.
#[derive(Default)]
pub(crate) struct Shown {
    pub(crate) fields: Json,
    pub(crate) focus: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) notice: Option<String>,
    pub(crate) waits_for: Option<String>,
    pub(crate) fault: Option<String>,
    pub(crate) events: Vec<(String, Json)>,
    pub(crate) answers: Vec<Answer>,
    pub(crate) updates: usize,
    pub(crate) frame: Frame,
    pub(crate) frames: usize,
    pub(crate) gone: bool,
}

#[derive(Default)]
pub(crate) struct Recorder(pub(crate) Mutex<Shown>);

impl Sink for Recorder {
    fn update(&self, update: Update) -> bool {
        let mut shown = self.0.lock().unwrap();
        if shown.gone {
            return false;
        }
        shown.updates += 1;
        if let Some(frame) = update.frame {
            shown.frame = frame;
            shown.frames += 1;
        }
        if let Some(fields) = update.fields {
            shown.fields = Json::Object(fields);
        }
        if let Some(focus) = update.focus {
            shown.focus = Some(focus).filter(|focus| !focus.is_empty());
        }
        shown.title = update.title.or(shown.title.take());
        shown.notice = update.notice.or(shown.notice.take());
        if let Some(waits_for) = update.waits_for {
            shown.waits_for = Some(waits_for).filter(|waits_for| !waits_for.is_empty());
        }
        shown.answers.extend(update.answers);
        let events = update.events.into_iter();
        shown.events.extend(events.map(|event| (event.name, Json::Object(event.value))));
        true
    }

    fn failed(&self, why: String) -> bool {
        let mut shown = self.0.lock().unwrap();
        shown.fault = Some(why);
        !shown.gone
    }
}

/// Of the pane, until a test resizes it.
pub(crate) const SIZE: Size = Size { cols: 80, rows: 24 };

/// A pane with a type's code running in it.
pub(crate) struct Typed {
    pub(crate) bench: Bench,
    pub(crate) pane: FixturePane,
    pub(crate) code: PaneCode,
    pub(crate) shown: Arc<Recorder>,
}

pub(crate) fn source(files: &[(&str, &str)]) -> PluginSource {
    let manifest = "name = \"shells\"\napi = \"0.13\"\n";
    PluginSource::in_memory(manifest, files, Layer::Local).unwrap()
}

pub(crate) fn object(value: Json) -> JsonMap {
    let Json::Object(map) = value else { panic!("{value} is no table of names") };
    map
}

impl Typed {
    pub(crate) fn new(text: &str) -> Typed {
        Typed::with(text, json!({}), json!({}))
    }

    pub(crate) fn with(text: &str, args: Json, saved: Json) -> Typed {
        Typed::in_bench(Bench::new(), text, args, saved)
    }

    pub(crate) fn within(limits: Limits, text: &str) -> Typed {
        Typed::in_bench(Bench::with(limits, MemoryStore::new()), text, json!({}), json!({}))
    }

    pub(crate) fn in_bench(mut bench: Bench, text: &str, args: Json, saved: Json) -> Typed {
        bench.load(&[source(&[("init.lua", ""), ("panes/it.lua", text)])]);
        bench.host.recorded().world.machine.daemon = "local".to_string();
        let directory = "/work".to_string();
        let shell =
            FixturePane { callsign: "shell".to_string(), directory, ..FixturePane::default() };
        let pane = bench.pane_like(shell);
        let (code, shown) = start(&bench, &pane, args, saved);
        Typed { bench, pane, code, shown }
    }

    pub(crate) fn shown(&self) -> MutexGuard<'_, Shown> {
        self.shown.0.lock().unwrap()
    }

    /// Presses a key, which takes away what the type told the person before, and gives what it
    /// tells them now.
    pub(crate) fn key(&self, chord: &str) -> Option<String> {
        self.shown().notice = None;
        self.code.tell(Told::Key {
            chord: chord.to_string(),
            came: CameAt::now(),
            place: Place::default(),
        });
        self.shown().notice.clone()
    }

    /// As [`Typed::key`], in a pane that holds rows.
    pub(crate) fn press(&self, chord: &str) -> Option<String> {
        self.input(RowsInput::Key(Chord::parse(chord).unwrap().pressed()))
    }

    pub(crate) fn input(&self, input: RowsInput) -> Option<String> {
        self.shown().notice = None;
        self.code.tell(Told::Input(input.into()));
        self.shown().notice.clone()
    }

    /// Sends inputs together, and gives what becomes of them once that is known.
    pub(crate) fn sends(&self, inputs: Vec<RowsInput>) -> Arc<Mutex<Option<Ended>>> {
        let became = Arc::new(Mutex::new(None));
        let over = Arc::clone(&became);
        for queued in Queued::together(inputs, move |ended| *over.lock().unwrap() = Some(ended)) {
            self.code.tell(Told::Input(queued));
        }
        became
    }

    /// The pane's rows down to the last that is not blank, with `>` before a selected one.
    pub(crate) fn rows(&self) -> Vec<String> {
        let text = |row: &LaidRow| format!("{}{}", if row.selected { ">" } else { "" }, row.text());
        let laid = self.shown().frame.laid_out(SIZE, one_cell_each);
        let mut rows: Vec<_> =
            laid.rows.iter().map(|row| text(row).trim_end().to_string()).collect();
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        rows
    }

    pub(crate) fn fields(&self) -> Json {
        self.shown().fields.clone()
    }

    pub(crate) fn fault(&self) -> Option<String> {
        self.shown().fault.clone()
    }
}

/// Starts the plugin's one type in `pane`.
pub(crate) fn start(
    bench: &Bench,
    pane: &FixturePane,
    args: Json,
    saved: Json,
) -> (PaneCode, Arc<Recorder>) {
    start_with_focus(bench, pane, args, saved, None)
}

pub(crate) fn start_with_focus(
    bench: &Bench,
    pane: &FixturePane,
    args: Json,
    saved: Json,
    focus: Option<&str>,
) -> (PaneCode, Arc<Recorder>) {
    let types = bench.runtime.pane_types().expect("every type has been read");
    let read = types[0].read.as_ref();
    let code = types[0].code.as_ref().unwrap_or_else(|| panic!("{:?}", read.err()));
    let shown = Arc::new(Recorder::default());
    let code = code.start(&pane.id, Arc::clone(&shown) as Arc<dyn Sink>);
    code.tell(Told::Open {
        args: object(args),
        fields: object(saved),
        focus: focus.map(str::to_string),
        size: Some(SIZE),
        on_screen: true,
    });
    (code, shown)
}

#[test]
fn resized_runs_for_a_new_size_and_its_failure_is_undone() {
    let typed = Typed::new(
        "return { content = 'shell',
           fields = {
             sizes = { type = 'string', default = '' },
             seen = { type = 'string', default = '' },
           },
           changed = { sizes = function(view) view.fields.seen = view.fields.sizes end },
           resized = function(view)
             view.fields.sizes = view.fields.sizes .. view.size.cols .. ';'
             if view.size.cols < 20 then view:fail('too narrow') end
           end }",
    );
    let resize = |cols| typed.code.tell(Told::Resized(Size { cols, rows: 24 }));
    resize(80);
    assert_eq!(typed.fields(), json!({ "sizes": "", "seen": "" }), "the size it opened at");
    resize(100);
    resize(100);
    assert_eq!(typed.fields(), json!({ "sizes": "100;", "seen": "100;" }));
    resize(10);
    assert_eq!(typed.fields(), json!({ "sizes": "100;", "seen": "100;" }));
    assert_eq!(typed.shown().notice.as_deref(), Some("too narrow"));
    resize(90);
    assert_eq!(typed.fields(), json!({ "sizes": "100;90;", "seen": "100;90;" }));
}

/// The daemon's side of a pane that is made three sizes while its first handler runs.
#[derive(Default)]
struct Dragged {
    shown: Recorder,
    code: OnceLock<Weak<PaneCode>>,
}

impl Sink for Dragged {
    fn update(&self, update: Update) -> bool {
        if update.fields.as_ref().is_some_and(|fields| fields["sizes"] == "begins;") {
            let code = self.code.get().and_then(Weak::upgrade).expect("the code runs");
            for cols in [90, 95, 100] {
                code.tell(Told::Resized(Size { cols, rows: 24 }));
            }
        }
        self.shown.update(update)
    }

    fn failed(&self, why: String) -> bool {
        self.shown.failed(why)
    }
}

#[test]
fn of_several_sizes_in_a_row_only_the_newest_is_told() {
    let mut bench = Bench::new();
    let text = "return { content = 'shell',
           fields = { sizes = { type = 'string', default = '' } },
           resized = function(view)
             view.fields.sizes = view.fields.sizes .. view.size.cols .. ';'
           end,
           keys = { ['cmd+j'] = function(view) view.fields.sizes = 'begins;' end } }";
    bench.load(&[source(&[("init.lua", ""), ("panes/it.lua", text)])]);
    let pane = bench.pane("shell");
    let types = bench.runtime.pane_types().expect("every type has been read");
    let dragged = Arc::new(Dragged::default());
    let code = types[0].code.as_ref().unwrap();
    let code = Arc::new(code.start(&pane.id, Arc::clone(&dragged) as Arc<dyn Sink>));
    dragged.code.set(Arc::downgrade(&code)).unwrap();
    let (args, fields) = (JsonMap::new(), JsonMap::new());
    let size = Some(Size { cols: 80, rows: 24 });
    code.tell(Told::Open { args, fields, focus: None, size, on_screen: true });
    code.tell(Told::Key {
        chord: "cmd+j".to_string(),
        came: CameAt::now(),
        place: Place::default(),
    });
    assert_eq!(dragged.shown.0.lock().unwrap().fields, json!({ "sizes": "begins;100;" }));
}

#[test]
fn a_key_runs_the_type_s_function_with_the_pane_s_fields() {
    let typed = Typed::new(
        "return { content = 'shell',
           fields = {
             count = { type = 'int', default = 0 },
             last = { type = 'string', optional = true },
           },
           events = { counted = { count = 'int' } },
           keys = { ['cmd+j'] = function(view)
             view.fields.count = view.fields.count + 1
             view.fields.last = ('%dx%d'):format(view.size.cols, view.size.rows)
             view:emit('counted', { count = view.fields.count })
           end },
           title = function(view) return 'at ' .. view.fields.count end }",
    );
    assert_eq!(typed.fields(), json!({ "count": 0 }));
    assert_eq!(typed.shown().title.as_deref(), Some("at 0"));
    typed.key("cmd+j");
    typed.code.tell(Told::Resized(Size { cols: 100, rows: 30 }));
    assert_eq!(typed.fields(), json!({ "count": 1, "last": "80x24" }));
    typed.key("cmd+j");
    assert_eq!(typed.fields(), json!({ "count": 2, "last": "100x30" }));
    assert_eq!(typed.shown().title.as_deref(), Some("at 2"));
    let events = std::mem::take(&mut typed.shown().events);
    let counted = |count| ("counted".to_string(), json!({ "count": count }));
    assert_eq!(events, [counted(1), counted(2)]);

    let updates = typed.shown().updates;
    typed.key("cmd+k");
    assert_eq!(typed.shown().updates, updates, "a key it does not declare does nothing");
}

#[test]
fn open_has_the_arguments_and_the_saved_fields() {
    let text = "return { content = 'shell',
        args = { name = 'string' },
        fields = {
          name = { type = 'string', optional = true },
          old = { type = 'int', default = 3 },
        },
        open = function(view, args) view.fields.name = view.fields.name or args.name end }";
    let new = Typed::with(text, json!({ "name": "given" }), json!({}));
    assert_eq!(new.fields(), json!({ "name": "given", "old": 3 }));

    let saved = json!({ "name": "kept", "old": "three", "gone": 1 });
    let again = Typed::with(text, json!({ "name": "given" }), saved);
    assert_eq!(again.fields(), json!({ "name": "kept", "old": 3 }));
    let dropped = again.bench.logged("plugin.pane.fields_dropped");
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0]["fields"], "gone, old");
}

#[test]
fn a_handler_that_fails_changes_nothing_and_sends_nothing() {
    let typed = Typed::new(
        "return { content = 'shell',
           fields = { text = { type = 'string', default = 'before' } },
           events = { said = {} },
           open = function(view) view.scratch.kept = 'before' end,
           keys = {
             ['cmd+j'] = function(view)
               view.fields.text, view.focus = 'after', 'list'
               view.scratch.kept, view.scratch.more = 'after', true
               view:emit('said')
               zeno.emit('shells', 'said', {})
               zeno.pane(view.pane):tag('half')
               view:close()
               error('boom', 0)
             end,
             ['cmd+k'] = function(view)
               view.fields.text = view.scratch.kept .. ', ' .. tostring(view.scratch.more)
             end,
           } }",
    );
    assert_eq!(typed.key("cmd+j").as_deref(), Some("boom"));
    assert_eq!(typed.fields(), json!({ "text": "before" }));
    assert_eq!(typed.shown().focus, None);
    assert!(typed.shown().events.is_empty());
    {
        let recorded = typed.bench.host.recorded();
        assert!(recorded.submissions.is_empty() && recorded.events.is_empty());
    }
    typed.key("cmd+k");
    assert_eq!(typed.fields(), json!({ "text": "before, nil" }));
}

#[test]
fn what_a_handler_sends_goes_out_once_it_has_ended() {
    let typed = Typed::new(
        "return { content = 'shell',
           fields = { sent = { type = 'string', optional = true } },
           keys = { ['cmd+j'] = function(view)
             local sent = zeno.pane(view.pane):close({ operation = 'shut' })
             view.fields.sent = sent.operation
             zeno.emit('shells', 'shut', {})
             local known, why = pcall(function() return sent.outcome end)
             zeno.log.info('told', { known = known, why = why })
           end } }",
    );
    assert_eq!(typed.key("cmd+j"), None);
    assert_eq!(typed.fields(), json!({ "sent": "shut" }));
    let told = typed.bench.logged("plugin.shells.told");
    assert_eq!(told[0]["known"], "false");
    assert!(told[0]["why"].contains("`outcome` is not known here"), "{told:?}");
    let recorded = typed.bench.host.recorded();
    assert_eq!(recorded.events.len(), 1);
    let [sent] = recorded.submissions.as_slice() else { panic!("one call goes out") };
    assert_eq!(sent.operation, format!("view:{}/shut", typed.pane.id));
}

#[test]
fn view_fail_tells_the_person_and_is_no_fault() {
    let typed = Typed::new(
        "return { content = 'shell',
           fields = { text = { type = 'string', default = 'before' } },
           keys = {
             ['cmd+j'] = function(view) view.fields.text = 'after' view:fail('not logged in') end,
             ['cmd+k'] = function(view)
               local ok = pcall(function() view:fail('caught') end)
               view.fields.text = tostring(ok)
             end,
           } }",
    );
    for _ in 0..12 {
        assert_eq!(typed.key("cmd+j").as_deref(), Some("not logged in"));
    }
    assert_eq!(typed.fields(), json!({ "text": "before" }));
    assert_eq!(typed.fault(), None);
    assert!(typed.bench.logged("plugin.handler.error").is_empty());
    assert_eq!(typed.key("cmd+k"), None);
    assert_eq!(typed.fields(), json!({ "text": "false" }));
}

#[test]
fn changed_runs_for_each_field_that_moved_until_none_does() {
    let typed = Typed::new(
        "return { content = 'shell',
           fields = {
             a = { type = 'int', default = 0 }, b = { type = 'int', default = 0 },
             log = { type = 'string', default = '' },
           },
           open = function(view) view.fields.a = 5 end,
           changed = {
             a = function(view)
               view.fields.log = view.fields.log .. 'a'
               view.fields.b = view.fields.a * 2
             end,
             b = function(view) view.fields.log = view.fields.log .. 'b' end,
           },
           keys = {
             ['cmd+j'] = function(view) view.fields.a = view.fields.a + 1 end,
             ['cmd+k'] = function(view) view.fields.a = view.fields.a end,
           } }",
    );
    assert_eq!(typed.fields(), json!({ "a": 5, "b": 0, "log": "" }), "not for what `open` set");
    typed.key("cmd+j");
    assert_eq!(typed.fields(), json!({ "a": 6, "b": 12, "log": "ab" }));
    typed.key("cmd+k");
    assert_eq!(typed.fields(), json!({ "a": 6, "b": 12, "log": "ab" }));
}

#[test]
fn fields_that_chase_each_other_fail_and_are_named() {
    let typed = Typed::new(
        "return { content = 'shell',
           fields = { a = { type = 'int', default = 0 }, b = { type = 'int', default = 0 } },
           changed = {
             a = function(view) view.fields.b = view.fields.b + 1 end,
             b = function(view) view.fields.a = view.fields.a + 1 end,
           },
           keys = { ['cmd+j'] = function(view) view.fields.a = 1 end } }",
    );
    for _ in 0..5 {
        let said = typed.key("cmd+j").expect("it fails");
        assert!(said.starts_with("these fields keep changing: "), "{said}");
        assert_eq!(typed.fields(), json!({ "a": 0, "b": 0 }));
    }
    let fault = typed.fault().expect("the pane says so until its code starts again");
    assert!(fault.starts_with("`changed."), "the key did nothing wrong: {fault}");
    assert_eq!(typed.key("cmd+j"), None);
    assert_eq!(typed.fields()["a"], 1);
}

#[test]
fn a_loop_of_changes_is_blamed_on_who_keeps_changing_them() {
    let typed = Typed::new(
        "return { content = 'shell',
           fields = { a = { type = 'bool', default = false }, z = { type = 'bool', default = false } },
           changed = {
             a = function(view) end,
             z = function(view)
               view.fields.a, view.fields.z = not view.fields.a, not view.fields.z
             end,
           },
           keys = { ['cmd+j'] = function(view) view.fields.z = true end } }",
    );
    for _ in 0..5 {
        assert!(typed.key("cmd+j").is_some());
    }
    let fault = typed.fault().expect("the pane says who is turned off");
    assert!(fault.starts_with("`changed.z`"), "{fault}");
}

#[test]
fn a_function_that_puts_back_what_it_changed_keeps_no_loop_going() {
    let typed = Typed::new(
        "return { content = 'shell',
           fields = { a = { type = 'bool', default = false }, z = { type = 'bool', default = false } },
           changed = {
             a = function(view)
               view.fields.a, view.fields.z = not view.fields.a, not view.fields.z
             end,
             z = function(view)
               view.fields.z = not view.fields.z
               view.fields.z = not view.fields.z
             end,
           },
           keys = { ['cmd+j'] = function(view) view.fields.a = true end } }",
    );
    for _ in 0..5 {
        assert!(typed.key("cmd+j").is_some());
    }
    let fault = typed.fault().expect("the pane says who is turned off");
    assert!(fault.starts_with("`changed.a`"), "{fault}");
}

#[test]
fn what_a_type_does_not_declare_is_refused() {
    for (does, saying) in [
        ("view.fields.typo = 1", "the type declares no field `typo`, only at"),
        ("local x = view.fields.typo", "the type declares no field `typo`"),
        ("view.fields.at = 'one'", "`at`"),
        ("view.fields.at = nil", "the field `at` has no value after `key cmd+j`"),
        ("view.other = 1", "`view.other` cannot be set"),
        ("local x = view.other", "`view` has no `other`"),
        ("view.fields.list[1] = 'x'", "so assign the whole field instead"),
        ("view:emit('typo')", "the type declares no event `typo`"),
        ("view:emit('went', { to = 'x' })", "view:emit: "),
        ("view:emit('went', { to = 1, typo = 1 })", "`typo` is not declared"),
        ("view:emit('went')", "`to` is missing"),
        ("view:act('list.down')", "this pane holds none"),
    ] {
        let typed = Typed::new(&format!(
            "return {{ content = 'shell',
               fields = {{
                 at = 'int', list = {{ type = 'list', of = 'string', default = {{ 'a' }} }},
               }},
               events = {{ went = {{ to = 'int' }} }},
               open = function(view) view.fields.at = 1 end,
               keys = {{ ['cmd+j'] = function(view) {does} end }} }}",
        ));
        let said = typed.key("cmd+j").unwrap_or_else(|| panic!("`{does}` is refused"));
        assert!(said.contains(saying), "`{does}`: {said}");
        assert_eq!(typed.fields(), json!({ "at": 1, "list": ["a"] }), "`{does}`");
    }
}

#[test]
fn title_only_says_what_to_call_the_pane() {
    for does in ["view.fields.at = 2", "view:emit('went')", "view:close()"] {
        let typed = Typed::new(&format!(
            "return {{ content = 'shell', fields = {{ at = {{ type = 'int', default = 1 }} }},
               events = {{ went = {{}} }},
               title = function(view) if view.fields.at > 1 then {does} end return 't' end,
               keys = {{ ['cmd+j'] = function(view) view.fields.at = 3 end }} }}",
        ));
        let said = typed.key("cmd+j").unwrap_or_else(|| panic!("`{does}` is refused"));
        assert!(said.contains("`title` only says what to call the pane"), "`{does}`: {said}");
        assert_eq!(typed.fields(), json!({ "at": 1 }));
    }
}

#[test]
fn a_type_whose_open_fails_stops_and_says_why() {
    let typed = Typed::new(
        "return { content = 'shell', fields = { a = { type = 'int', default = 1 } },
           open = function(view) view.fields.a = 2 error('no repository', 0) end,
           keys = { ['cmd+j'] = function(view) view.fields.a = 3 end } }",
    );
    assert_eq!(typed.fault().as_deref(), Some("no repository"));
    typed.key("cmd+j");
    assert_eq!(typed.shown().updates, 0, "its fields stay as they were saved");
}

#[test]
fn a_required_field_that_open_leaves_empty_stops_the_type() {
    let typed = Typed::new("return { content = 'shell', fields = { root = 'string' } }");
    let fault = typed.fault().expect("it says so");
    assert!(fault.starts_with("the field `root` has no value after `open`"), "{fault}");
}

#[test]
fn a_function_that_keeps_failing_is_turned_off_and_the_others_run_on() {
    let typed = Typed::new(
        "return { content = 'shell', fields = { a = { type = 'int', default = 0 } },
           keys = {
             ['cmd+j'] = function(view) error('boom', 0) end,
             ['cmd+k'] = function(view) view.fields.a = view.fields.a + 1 end,
           } }",
    );
    for _ in 0..5 {
        assert_eq!(typed.key("cmd+j").as_deref(), Some("boom"));
    }
    let fault = typed.fault().expect("the pane says so until its code starts again");
    assert!(fault.starts_with("`key cmd+j` at `panes/it.lua:3` failed 5 times."), "{fault}");
    assert_eq!(typed.key("cmd+j"), None);
    typed.key("cmd+k");
    assert_eq!(typed.fields(), json!({ "a": 1 }));
    assert_eq!(typed.bench.logged("plugin.handler.disabled").len(), 1);
}

#[test]
fn a_failure_in_changed_undoes_the_key_and_counts_against_changed() {
    let typed = Typed::new(
        "return { content = 'shell', fields = { a = { type = 'int', default = 0 } },
           changed = { a = function() error('boom', 0) end },
           keys = { ['cmd+j'] = function(view) view.fields.a = view.fields.a + 1 end } }",
    );
    for _ in 0..5 {
        assert_eq!(typed.key("cmd+j").as_deref(), Some("boom"));
        assert_eq!(typed.fields(), json!({ "a": 0 }));
    }
    let fault = typed.fault().expect("the pane says so until its code starts again");
    assert!(fault.starts_with("`changed.a` at "), "{fault}");
    assert_eq!(typed.key("cmd+j"), None);
    assert_eq!(typed.fields(), json!({ "a": 1 }));
}

#[test]
fn a_pane_may_save_so_much() {
    let typed = Typed::within(
        Limits { pane_fields_bytes: 100, ..Limits::default() },
        "return { content = 'shell', fields = { a = { type = 'string', default = '' } },
           keys = { ['cmd+j'] = function(view)
             view.fields.a = view.fields.a .. ('x'):rep(60)
           end } }",
    );
    assert_eq!(typed.key("cmd+j"), None);
    let said = typed.key("cmd+j").expect("it is refused");
    assert!(said.contains("and the most is 100"), "{said}");
    assert_eq!(typed.fields()["a"].as_str().map(str::len), Some(60));
}

#[test]
fn two_panes_of_a_type_share_nothing_but_the_plugin_s_store() {
    let typed = Typed::new(
        "local presses = 0
         return { content = 'shell', fields = { said = { type = 'string', default = '' } },
           keys = { ['cmd+j'] = function(view)
             presses = presses + 1
             zeno.store:set('all', (zeno.store:get('all') or 0) + 1)
             view.fields.said = presses .. ' of ' .. zeno.store:get('all')
           end } }",
    );
    let (other, shown) = start(&typed.bench, &typed.pane, json!({}), json!({}));
    typed.key("cmd+j");
    other.tell(Told::Key {
        chord: "cmd+j".to_string(),
        came: CameAt::now(),
        place: Place::default(),
    });
    assert_eq!(typed.fields(), json!({ "said": "1 of 1" }));
    assert_eq!(shown.0.lock().unwrap().fields, json!({ "said": "1 of 2" }));
}

#[test]
fn a_pane_that_is_gone_ends_its_state() {
    let typed = Typed::new(
        "return { content = 'shell', fields = { a = { type = 'int', default = 0 } },
           keys = { ['cmd+j'] = function(view)
             view.fields.a = view.fields.a + 1
             view:close()
           end } }",
    );
    typed.shown().gone = true;
    typed.key("cmd+j");
    assert!(typed.bench.host.recorded().submissions.is_empty(), "nothing is sent for it");
    typed.shown().gone = false;
    typed.key("cmd+j");
    assert_eq!(typed.fields(), json!({ "a": 0 }), "its state has ended");
}

#[test]
fn a_type_knows_the_id_of_a_pane_it_opens_before_the_pane_is_there() {
    let mut typed = Typed::new(
        "return { content = 'shell',
           fields = {
             viewer = { type = 'pane', optional = true },
             seen = { type = 'string', default = '' },
           },
           keys = {
             ['cmd+j'] = function(view)
               view.fields.viewer = view:open_pane{ type = '.shell', args = { at = 'x' } }
               view.fields.seen = tostring(zeno.pane(view.fields.viewer).opening)
               zeno.pane.call_latest(view.fields.viewer, 'show', { line = 1 })
             end,
             ['cmd+k'] = function(view)
               local viewer = zeno.pane(view.fields.viewer)
               view.fields.seen = viewer and tostring(viewer.opening) or 'gone'
             end,
             ['cmd+l'] = function(view)
               view.scratch.lost = view:open_pane{}
               zeno.pane.call_latest(view.scratch.lost, 'show')
               error('boom', 0)
             end,
             ['cmd+o'] = function(view) view:open_pane{ operation = 'mine' } end,
           } }",
    );
    typed.key("cmd+j");
    let opened = typed.fields()["viewer"].as_str().expect("the id of the pane").to_string();
    assert_eq!(typed.fields()["seen"], "true");
    {
        let recorded = typed.bench.host.recorded();
        let Intent::New { pane, typed: made, placement, .. } = &recorded.submissions[0].intent
        else {
            panic!("{:?}", recorded.submissions[0].intent)
        };
        assert_eq!(pane.as_deref(), Some(opened.as_str()));
        assert_eq!(made.name.as_deref(), Some("shells.shell"));
        assert_eq!(made.args, object(json!({ "at": "x" })));
        let placement = placement.as_ref().expect("a placement");
        assert_eq!(placement.beside.as_deref(), Some(typed.pane.id.as_str()));
        assert_eq!(placement.split.as_deref(), Some("right"));
        let calls = recorded.latest_calls.iter().map(|call| (call.pane.as_str(), &call.args));
        let args = object(json!({ "line": 1 }));
        assert_eq!(calls.collect::<Vec<_>>(), [(opened.as_str(), &args)]);
    }
    typed.key("cmd+k");
    assert_eq!(typed.fields()["seen"], "true");

    typed.bench.finish(1, Ending::refused(Reason::Cannot));
    typed.key("cmd+k");
    assert_eq!(typed.fields()["seen"], "gone");

    assert_eq!(typed.key("cmd+l").as_deref(), Some("boom"));
    assert_eq!(typed.bench.host.recorded().submissions.len(), 1);
    assert_eq!(typed.bench.host.recorded().latest_calls.len(), 1);
    let named = typed.key("cmd+o").expect("a refusal");
    assert!(named.contains("leave `operation` out"), "{named}");
}

#[test]
fn a_type_that_loops_for_ever_is_interrupted() {
    let typed = Typed::new(
        "return { content = 'shell', fields = { a = { type = 'int', default = 0 } },
           keys = { ['cmd+j'] = function(view) view.fields.a = 1 while true do end end } }",
    );
    let said = typed.key("cmd+j").expect("it is stopped");
    assert!(said.contains("budget"), "{said}");
    assert_eq!(typed.fields(), json!({ "a": 0 }));
}

#[test]
fn a_type_without_memory_left_stops_in_its_pane() {
    let typed = Typed::within(
        Limits { pane_memory_bytes: 4 * 1024 * 1024, ..Limits::default() },
        "return { content = 'shell', fields = { a = { type = 'int', default = 0 } },
           keys = { ['cmd+j'] = function(view)
             local held = {}
             for i = 1, 1000 do held[i] = ('x'):rep(64 * 1024) .. i end
           end } }",
    );
    assert_eq!(typed.key("cmd+j"), None);
    assert_eq!(typed.fault().as_deref(), Some("It used all 4 MiB of memory a plugin may."));
    assert!(typed.bench.loaded("shells"), "its plugin runs on");
}

#[test]
fn a_focus_that_is_taken_away_does_not_come_back() {
    let typed = Typed::new(
        "return { content = 'shell',
           keys = {
             ['cmd+j'] = function(view) view.focus = 'list' end,
             ['cmd+k'] = function(view) view.focus = nil end,
           } }",
    );
    typed.key("cmd+j");
    assert_eq!(typed.shown().focus.as_deref(), Some("list"));
    typed.key("cmd+k");
    assert_eq!(typed.shown().focus, None);
}

#[test]
fn an_operation_is_forgotten_in_its_turn_and_not_by_a_handler_that_fails() {
    let typed = Typed::new(
        "return { content = 'shell', fields = { knows = { type = 'string', default = '' } },
           keys = {
             ['cmd+j'] = function(view) zeno.pane(view.pane):close({ operation = 'mark' }) end,
             ['cmd+k'] = function(view) zeno.forget('mark') error('boom', 0) end,
             ['cmd+l'] = function(view)
               view.fields.knows = tostring(zeno.intent('mark') ~= nil)
             end,
             ['cmd+m'] = function(view)
               zeno.pane(view.pane):close({ operation = 'brief' })
               zeno.forget('brief')
             end,
             ['cmd+n'] = function(view)
               view.fields.knows = tostring(zeno.intent('brief') ~= nil)
             end,
           } }",
    );
    typed.key("cmd+j");
    assert_eq!(typed.key("cmd+k").as_deref(), Some("boom"));
    typed.key("cmd+l");
    assert_eq!(typed.fields(), json!({ "knows": "true" }));
    typed.key("cmd+m");
    typed.key("cmd+n");
    assert_eq!(typed.fields(), json!({ "knows": "false" }));
}

#[test]
fn a_pane_that_is_gone_sends_nothing_more() {
    let typed = Typed::new(
        "return { content = 'shell',
           keys = {
             ['cmd+j'] = function(view) zeno.pane(view.pane):close({ operation = 'late' }) end,
           } }",
    );
    typed.shown().gone = true;
    typed.key("cmd+j");
    assert!(typed.bench.host.recorded().submissions.is_empty());
}

#[test]
fn the_code_of_a_plugin_that_loads_again_does_nothing_more() {
    let text = "return { content = 'shell', fields = { a = { type = 'int', default = 0 } },
           open = function(view) zeno.pane(view.pane):close({ operation = 'opened' }) end,
           keys = { ['cmd+j'] = function(view) view.fields.a = view.fields.a + 1 end } }";
    let mut typed = Typed::new(text);
    let before = typed.bench.runtime.pane_types().unwrap().remove(0).code.unwrap();
    let opened = || typed.bench.host.recorded().submissions.len();
    assert_eq!(opened(), 1);

    let again = source(&[("init.lua", "-- changed"), ("panes/it.lua", text)]);
    typed.bench.load(&[again]);
    typed.key("cmd+j");
    assert_eq!(typed.fields(), json!({ "a": 0 }), "the pane waits for the new code");
    let late = before.start(&typed.pane.id, Arc::new(Recorder::default()));
    let (args, fields) = (JsonMap::new(), JsonMap::new());
    late.tell(Told::Open { args, fields, focus: None, size: None, on_screen: true });
    assert_eq!(typed.bench.host.recorded().submissions.len(), 1, "the new code opens it");
}

#[test]
fn a_plugin_cannot_name_an_operation_as_a_pane_s_are_named() {
    let mut bench = Bench::running(
        "zeno.on('pane.opened', function(event)
           print(pcall(zeno.intent, 'view:report/refresh'))
           print(pcall(zeno.intent, 'view:report'))
         end)",
    );
    bench.pane("shell");
    let printed = bench.printed();
    assert!(printed[0].starts_with("false") && printed[0].contains("view:"), "{printed:?}");
    assert!(printed[1].starts_with("true"), "{printed:?}");
}

#[test]
fn a_shell_s_type_takes_files_and_has_no_target() {
    let typed = Typed::new(
        "return { content = 'shell', fields = { said = { type = 'string', default = '' } },
           drop = function(view, files, target)
             view.fields.said = #files .. ' ' .. files[2].path .. ' ' .. tostring(target)
             if #files == 3 then view:fail('Three are too many.') end
           end }",
    );
    let drop_files = |paths: &[&str]| {
        let file = |path: &&str| FileRef { path: (*path).to_string(), ..FileRef::default() };
        typed
            .code
            .tell(Told::Drop { files: paths.iter().map(file).collect(), place: Place::default() });
        typed.shown().notice.take()
    };
    assert_eq!(drop_files(&["/a", "/b"]), None);
    assert_eq!(drop_files(&["/a", "/c", "/d"]).as_deref(), Some("Three are too many."));
    assert_eq!(typed.fields()["said"], "2 /b nil");
    assert_eq!(typed.fault(), None);
}
