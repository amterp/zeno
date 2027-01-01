//! Pane types a plugin defines in its `panes/` (`docs/pane-types.md`).

use zeno_core::pane_type::Content;
use zeno_core::plugin_action::ActionRunOn;
use zeno_lua::command::ParamType;
use zeno_lua::host::Intent;
use zeno_lua::loader::{Layer, PluginSource};
use zeno_lua::pane_type::TypeRead;
use zeno_lua::runtime::{FirstCommand, PluginType};

use crate::bench::Bench;

const BOOKMARKS: &str = include_str!("../../../../docs/pane-types-model/panes/bookmarks.lua");

fn with_types(files: &[(&str, &str)]) -> PluginSource {
    let mut all = vec![("init.lua", "")];
    all.extend(files);
    let manifest = "name = \"shells\"\napi = \"0.13\"\n";
    PluginSource::in_memory(manifest, &all, Layer::Local).unwrap()
}

fn types_of(bench: &Bench) -> Vec<PluginType> {
    bench.runtime.pane_types().expect("every type has been read")
}

/// What the type in `text` says about itself, or why it is none.
fn read(text: &str) -> Result<TypeRead, String> {
    let mut bench = Bench::new();
    bench.load(&[with_types(&[("panes/it.lua", text)])]);
    types_of(&bench).remove(0).read
}

fn refused(text: &str) -> String {
    read(text).expect_err(text)
}

#[test]
fn a_type_is_read_from_its_file_and_named_after_its_plugin() {
    let mut bench = Bench::new();
    bench.load(&[with_types(&[("panes/bookmarks.lua", BOOKMARKS)])]);
    let types = types_of(&bench);
    assert_eq!(types.len(), 1);
    assert_eq!(types[0].name, "shells.bookmarks");
    assert_eq!(types[0].plugin.source, "local");
    let TypeRead { declaration, runs_code, .. } = types[0].read.clone().unwrap();
    assert!(runs_code);
    assert_eq!(declaration.content, Content::Shell);
    let [field] = declaration.fields.as_slice() else { panic!("{:?}", declaration.fields) };
    assert_eq!((field.name.as_str(), field.kind), ("bookmarks", ParamType::File));
    assert!(field.repeatable && field.required);
    assert_eq!(field.default, Some(serde_json::json!([])));
    assert_eq!(declaration.events[0].name, "bookmarked");
    assert_eq!(declaration.events[0].fields[0].kind, ParamType::File);
    assert_eq!(declaration.methods[0].name, "bookmarks");
    assert_eq!(declaration.keys, ["cmd+j"]);
}

#[test]
fn a_type_whose_code_is_a_program_is_read_from_its_toml() {
    let fruit =
        "contract = '0.1'\ncontent = 'rows'\ncommand = ['fruit-pane']\nkeys.enter = 'eat'\n";
    let plain = "return { content = 'shell' }";
    let mut bench = Bench::new();
    bench.load(&[with_types(&[
        ("panes/fruit.toml", fruit),
        ("panes/both.lua", plain),
        ("panes/both.toml", fruit),
        ("panes/lib/other.toml", fruit),
    ])]);
    let types = types_of(&bench);
    let names: Vec<_> = types.iter().map(|found| found.name.as_str()).collect();
    assert_eq!(names, ["shells.both", "shells.fruit"]);
    let twice = types[0].read.as_ref().unwrap_err();
    assert!(twice.contains("panes/both.lua and panes/both.toml both define"), "{twice}");
    let TypeRead { declaration, program, .. } = types[1].read.clone().unwrap();
    assert_eq!((declaration.content, declaration.keys), (Content::Rows, vec!["enter".to_string()]));
    assert_eq!(program.unwrap().command, ["fruit-pane"]);
    assert!(types[1].code.is_none(), "no Lua runs for it");
}

#[test]
fn a_type_that_only_picks_its_content_runs_no_code() {
    let TypeRead { declaration, runs_code, .. } = read("return { content = 'shell' }").unwrap();
    assert!(!runs_code);
    assert_eq!(declaration, zeno_lua::declaration::Declaration::plain(Content::Shell));
}

#[test]
fn a_type_may_say_that_its_panes_open_on_the_workstation() {
    for (rest, expected) in [
        ("", ActionRunOn::Pane),
        ("run_on = 'pane'", ActionRunOn::Pane),
        ("run_on = 'workstation'", ActionRunOn::Workstation),
    ] {
        let read = read(&format!("return {{ content = 'shell', {rest} }}")).unwrap();
        assert_eq!((read.declaration.run_on, read.runs_code), (expected, false), "{rest}");
    }
}

#[test]
fn a_type_shares_code_with_its_plugin_and_does_nothing_as_it_is_read() {
    let mut bench = Bench::new();
    let shared = "return { names = { 'one', 'two' }, off = zeno.config.off }";
    let uses = "local shared = require('lib.shared')
        return { content = 'shell', fields = { it = { type = 'enum', values = shared.names } },
            open = function(view) view.fields.it = 'one' end }";
    let acts = "zeno.exec({ 'true' }, { on_exit = print }) return { content = 'shell' }";
    let listens = "zeno.on('pane.opened', print) return { content = 'shell' }";
    let writes = "zeno.fs.write('/tmp/x', '') return { content = 'shell' }";
    bench.load(&[with_types(&[
        ("lib/shared.lua", shared),
        ("panes/acts.lua", acts),
        ("panes/listens.lua", listens),
        ("panes/uses.lua", uses),
        ("panes/writes.lua", writes),
    ])]);
    for each in types_of(&bench) {
        if each.name == "shells.uses" {
            assert_eq!(each.read.unwrap().declaration.fields[0].values, ["one", "two"]);
        } else {
            let why = each.read.unwrap_err();
            assert!(why.contains(":1: a pane type's file only returns"), "{}: {why}", each.name);
        }
    }
}

#[test]
fn one_bad_file_stops_no_other_and_not_its_plugin() {
    let mut bench = Bench::new();
    bench.load(&[with_types(&[
        ("panes/broken.lua", "return {"),
        ("panes/endless.lua", "while true do end"),
        ("panes/Good.lua", "return { content = 'shell' }"),
        ("panes/good.lua", "return { content = 'shell' }"),
        (
            "panes/greedy.lua",
            "local held = {} while true do held[#held + 1] = ('x'):rep(1e6) .. #held end",
        ),
        ("panes/lib/helper.lua", "return 1"),
    ])]);
    let types = types_of(&bench);
    let good: Vec<_> =
        types.iter().filter(|each| each.read.is_ok()).map(|each| each.name.as_str()).collect();
    assert_eq!(good, ["shells.good"]);
    let why =
        |name: &str| types.iter().find(|each| each.name == name).unwrap().read.clone().unwrap_err();
    assert!(why("shells.broken").starts_with("panes/broken.lua:1:"), "{}", why("shells.broken"));
    assert!(why("shells.endless").contains("ran past its budget"), "{}", why("shells.endless"));
    assert!(why("shells.greedy").contains("memory"), "{}", why("shells.greedy"));
    assert!(why("shells.Good").contains("named by its file"));
    assert_eq!(bench.logged("plugin.pane_type.refused").len(), 4);
    assert_eq!(bench.status("shells").recent_errors.len(), 4);
}

#[test]
fn the_types_of_a_plugin_that_does_not_run_say_so() {
    let mut bench = Bench::new();
    let good = ("panes/good.lua", "return { content = 'shell' }");
    let before = bench.runtime.types_revision();
    bench.load(&[with_types(&[good])]);
    let loaded = bench.runtime.types_revision();
    assert!(loaded > before);
    assert!(types_of(&bench)[0].read.is_ok());

    let shells = zeno_lua::host::PluginId::new("shells").unwrap();
    bench.runtime.disable(&shells);
    assert!(bench.runtime.types_revision() > loaded);
    let why = types_of(&bench)[0].read.clone().unwrap_err();
    assert!(why.contains("`shells` does not run. It is turned off"), "{why}");
    bench.runtime.enable(&shells);
    assert!(types_of(&bench)[0].read.is_ok());

    let manifest = "name = \"shells\"\napi = \"0.13\"\n";
    let broken = PluginSource::in_memory(manifest, &[("init.lua", "nope("), good], Layer::Local);
    bench.load(&[broken.unwrap()]);
    let why = types_of(&bench)[0].read.clone().unwrap_err();
    assert!(why.contains("`shells` did not load: init.lua:1:"), "{why}");
}

#[test]
fn a_mistake_in_a_type_is_named() {
    let shell = |rest: &str| format!("return {{ content = 'shell', {rest} }}");
    let rows = |rest: &str| format!("return {{ content = 'rows', draw = print, {rest} }}");
    let web = |rest: &str| format!("return {{ content = 'web', {rest} }}");
    for (text, said) in [
        ("return 1".to_string(), "returns the type's table, and this one returned a"),
        ("return {}".to_string(), "`content` says what the type's panes hold"),
        ("return { content = 'grid' }".to_string(), "and is \"grid\""),
        ("return { content = 'conversation' }".to_string(), "and is \"conversation\""),
        ("return { content = 'rows' }".to_string(), "has a function `draw`"),
        (rows("run = 'top'"), "a type that holds rows has none"),
        (rows("keys = { j = 'dwon' }"), "a list has no command `dwon`, only down, up"),
        (rows("keys = { j = 3 }"), "`keys[\"j\"]` is a function or a list's command"),
        (rows("keys = { ['cmd+jj'] = print }"), "`jj` is not a key"),
        (rows("titel = print"), "Did you mean `title`?"),
        (web("run = 'top'"), "a type that holds web has none"),
        (
            web("draw = function() return {} end"),
            "only a type with `content = \"rows\"` holds them",
        ),
        (web("resized = function() end"), "a type that holds web has neither"),
        (web("keys = { j = 'down' }"), "only a pane that holds rows has lists"),
        (shell("draw = function() end"), "`draw` gives rows"),
        (shell("opened = print"), "the type has `opened`, and it takes only"),
        (shell("open = 'now'"), "`open` is a function, and was given a string"),
        (shell("fields = { top = 'integer' }"), "`fields.top` needs a `type`"),
        (shell("fields = { top = { type = 'int', required = true } }"), "has `required`"),
        (shell("fields = { Top = 'int' }"), "is named `Top`"),
        (
            shell("fields = { top = { type = 'int', default = '1' } }"),
            "its default: `top` takes a whole number",
        ),
        (shell("fields = { all = 'list' }"), "`fields.all` needs `of`"),
        (shell("fields = { all = { type = 'int', of = 'int' } }"), "this is no list"),
        (shell("fields = { how = 'enum' }"), "an `enum` lists its `values`"),
        (shell("changed = { top = print }"), "`fields` has no `top`"),
        (shell("fields = { top = 'int' }, events = { top = {} }"), "both a field and an event"),
        (shell("methods = { show = print }"), "`methods.show` is a table"),
        (shell("methods = { show = {} }"), "`methods.show`: `run` is a function"),
        (shell("keys = { ['cmd+jj'] = print }"), "`jj` is not a key"),
        (shell("keys = { ['cmd+shift+j'] = print, ['shift+cmd+j'] = print }"), "another spelling"),
        (shell("keys = { j = 'down' }"), "only a pane that holds rows has lists"),
        (shell("run_on = 'laptop'"), "`run_on` is \"pane\" or \"workstation\""),
        (shell("run_on = true"), "`run_on` is \"pane\" or \"workstation\""),
    ] {
        let why = refused(&text);
        assert!(why.starts_with("panes/it.lua") && why.contains(said), "{text}\n  said {why}");
    }
}

#[test]
fn a_length_of_time_may_be_written_out_as_a_default() {
    let said =
        "return { content = 'shell', fields = { every = { type = 'duration', default = '10m' } } }";
    let read = read(said).unwrap();
    assert_eq!(read.declaration.fields[0].default, Some(serde_json::json!(600_000)));
}

#[test]
fn run_is_a_line_or_a_function_of_the_arguments_that_returns_one() {
    let mut bench = Bench::new();
    let made = "local shared = require('lib.shared')
        return { content = 'shell', args = { path = 'string' },
            run = function(args) return shared.editor .. ' ' .. args.path end }";
    let failing = "return { content = 'shell', run = function(args) return args.path end }";
    let acts = "return { content = 'shell', run = function() zeno.exec({ 'true' }) end }";
    let endless = "return { content = 'shell', run = function() while true do end end }";
    bench.load(&[with_types(&[
        ("lib/shared.lua", "return { editor = 'vi' }"),
        ("panes/line.lua", "return { content = 'shell', run = 'lazygit' }"),
        ("panes/made.lua", made),
        ("panes/failing.lua", failing),
        ("panes/acts.lua", acts),
        ("panes/endless.lua", endless),
    ])]);
    let line_of = |name: &str, args: serde_json::Value| {
        let types = types_of(&bench);
        let found = types.iter().find(|found| found.name == format!("shells.{name}")).unwrap();
        assert!(!found.read.as_ref().unwrap().runs_code, "{name}: a pane of it runs nothing");
        match found.first_command.clone().expect(name) {
            FirstCommand::Line(line) => Ok(line),
            FirstCommand::From(code) => code.first_command(args.as_object().unwrap()),
        }
    };
    let none = || serde_json::json!({});
    assert_eq!(line_of("line", none()).unwrap(), "lazygit");
    assert_eq!(line_of("made", serde_json::json!({ "path": "a.txt" })).unwrap(), "vi a.txt");
    for (name, says) in
        [("failing", "not nothing"), ("acts", "`run` only a line"), ("endless", "past its budget")]
    {
        let why = line_of(name, none()).unwrap_err();
        assert!(why.contains(says), "{name}: {why}");
    }
    assert!(refused("return { content = 'shell', run = 3 }").contains("`run` is a line"));
    assert!(refused("return { content = 'shell', run = ' ' }").contains("not empty"));
}

#[test]
fn a_plugin_names_a_type_of_its_own_with_a_dot() {
    let mut bench = Bench::running(
        "zeno.on('pane.opened', function()
           zeno.pane.new{ operation = 'own', type = '.viewer' }
           zeno.pane.new{ operation = 'other', type = 'files.viewer' }
         end)",
    );
    bench.pane("otter");
    let recorded = bench.host.recorded();
    let named = recorded.submissions.iter().map(|sent| match &sent.intent {
        Intent::New { typed, .. } => typed.name.as_deref(),
        other => panic!("{other:?}"),
    });
    assert_eq!(named.collect::<Vec<_>>(), [Some("subject.viewer"), Some("files.viewer")]);
}
