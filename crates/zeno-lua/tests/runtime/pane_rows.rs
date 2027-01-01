//! A pane type that holds rows (`docs/pane-types.md`, section 5).

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use zeno_core::file_ref::FileRef;
use zeno_core::input::Chord;
use zeno_lua::Limits;
use zeno_lua::host::{Host, JsonMap, OutputStream, SpawnExit, WriteFile};
use zeno_lua::pane_code::{Behavior, Ended, Place, Sink, Told, Update};
use zeno_lua::testing::{RecordingHost, SpawnFixtureEvent};
use zeno_lua::workspace::Window;
use zeno_rows::{Color, Dropped, Frame, NamedColor, RowsInput, Size, Under, one_cell_each};

use crate::bench::Bench;
use crate::pane_code::{Recorder, SIZE, Typed, source, start_with_focus};

/// A type with a list of three files. `more` is of its table, and `drawn` of what it draws, before
/// the list.
fn picker(more: &str, drawn: &str) -> String {
    format!(
        "local ui = require('zeno.ui')
         local function fill(view, paths)
           local items = {{}}
           for _, path in ipairs(paths) do items[#items + 1] = {{ path = path }} end
           view.scratch.files:set(items)
         end
         return {{ content = 'rows',
           fields = {{
             file = {{ type = 'string', optional = true }},
             filter = {{ type = 'string', default = '' }},
             text = {{ type = 'string', default = '' }},
             said = {{ type = 'string', default = '' }},
           }},
           open = function(view)
             view.scratch.files = zeno.list({{ key = 'path', text = 'path' }})
             fill(view, {{ 'a.rs', 'b.rs', 'c.md' }})
           end,
           draw = function(view)
             return {{
               {drawn}
               ui.list({{
                 id = 'files', source = view.scratch.files, selected = 'file', filter = 'filter',
                 empty = 'No files',
                 row = function(item) return {{ {{ item.path }} }} end,
               }}),
             }}
           end,
           {more}
         }}"
    )
}

/// What a pane says when it opens and `draw` returns `pieces`.
fn refused(pieces: &str) -> String {
    let typed = Typed::new(&format!(
        "local ui, list = require('zeno.ui'), nil
return {{ content = 'rows',
  fields = {{
    text = 'string', many = {{ type = 'list', of = 'string', default = {{}} }},
    on = {{ type = 'bool', default = false }}, must = 'string',
    file = {{ type = 'string', optional = true }},
  }},
  open = function(view)
    view.fields.text, view.fields.must = '', ''
    list = zeno.list()
    list:set({{ {{ text = 'one' }}, {{ text = 'two' }} }})
  end,
  draw = function(view) return {{
{pieces}
  }} end }}"
    ));
    typed.fault().unwrap_or_else(|| panic!("`{pieces}` is refused, and gave {:?}", typed.rows()))
}

#[test]
fn a_type_draws_its_pieces_and_a_row_for_each_item_on_screen() {
    let typed = Typed::new(&picker(
        "keys = {
           r = function(view) fill(view, { 'c.md', 'd.md' }) end,
           x = function(view) fill(view, {}) end,
         }",
        "ui.line({ { 'Files', bold = true }, { ' here' }, right = { { '3' } } }),
         view.fields.file and ui.line({ { view.fields.file } }),
         nil,
         false,",
    ));
    let title = format!("Files here{}3", " ".repeat(69));
    assert_eq!(typed.rows(), [title.as_str(), "a.rs", ">a.rs", "b.rs", "c.md"]);
    assert_eq!(typed.fields()["file"], "a.rs", "a list selects its first item");

    typed.press("down");
    assert_eq!(typed.press("j"), None);
    assert_eq!(typed.rows(), [title.as_str(), "c.md", "a.rs", "b.rs", ">c.md"]);
    typed.press("r");
    assert_eq!(typed.rows(), [title.as_str(), "c.md", ">c.md", "d.md"]);
    typed.press("x");
    assert_eq!(typed.rows(), [title.as_str(), "No files"]);
    assert_eq!(typed.fields()["file"], json!(null));
}

#[test]
fn an_item_reaches_row_as_it_was_given_and_a_part_left_out_keeps_its_column() {
    let typed = Typed::new(
        "local ui, list = require('zeno.ui'), nil
         return { content = 'rows',
           open = function(view)
             list = zeno.list()
             list:append({ { n = 1, tags = { 'x', 'y' } }, { n = 2, deep = { of = 'z' } } })
           end,
           draw = function(view) return { ui.list({ id = 'all', source = list,
             columns = { { width = 3, align = 'right' }, { min = 4 }, { width = 2 } },
             row = function(item)
               return { { item.n, fg = 'red' }, item.deep and { item.deep.of }, { '#' } }
             end,
           }) } end }",
    );
    assert_eq!(typed.fault(), None);
    let end = |text: &str| format!("  {text}{}#", " ".repeat(76 - text.len()));
    assert_eq!(typed.rows(), [end("1"), end("2 z")]);
    let fg = typed.shown().frame.parts[0].rows[0].row.spans[0].style.fg;
    assert_eq!(fg, Some(Color::Theme { named: NamedColor::Red, bright: false }));
}

#[test]
fn a_mistake_in_a_piece_is_named_at_its_line() {
    let list = |rest: &str| format!("ui.list({{ id = 'all', source = list, {rest} }})");
    let row = |row: &str| list(&format!("row = function(item) return {row} end"));
    for (piece, says) in [
        ("ui.line('Files')".to_string(), "ui.line takes a table, and was given a string"),
        ("ui.line({ 'Files' })".to_string(), "write { \"Files\" } and not only \"Files\""),
        ("ui.line({ { 'Files', bald = true } })".to_string(), "Did you mean `bold`?"),
        ("ui.line({ { 'Files' }, bold = true })".to_string(), "`bold` is of one part of a row"),
        ("ui.line({ { 'Files', fg = 'rde' } })".to_string(), "`fg` is \"rde\""),
        ("ui.line({ { fg = 'red' } })".to_string(), "its text comes first"),
        ("ui.line({ { { 'Files' } } })".to_string(), "a row has one level of them"),
        ("ui.line({ { 'Files' }, right = 'x' })".to_string(), "write { \"x\" }"),
        ("ui.input({ field = 'text' })".to_string(), "ui.input: it needs `id`"),
        ("ui.input({ id = 'a.b', field = 'text' })".to_string(), "has no `.` in it"),
        ("ui.input({ id = 'say' })".to_string(), "ui.input `say`: it needs `field`"),
        ("ui.input({ id = 'say', field = 'txt' })".to_string(), "`txt`"),
        ("ui.input({ id = 'say', field = 'on' })".to_string(), "has to be a `string`"),
        ("ui.input({ id = 'say', field = 'many' })".to_string(), "has to be a `string`"),
        ("ui.input({ id = 'say', field = 'text', submit = 'go' })".to_string(), "a function"),
        (list(""), "ui.list `all`: it needs `row`"),
        ("ui.list({ id = 'all', row = print })".to_string(), "`source` is what `zeno.list`"),
        (list("row = print, colums = {}"), "Did you mean `columns`?"),
        (list("row = print, height = 0"), "1 or more, and was given 0"),
        (list("row = print, follow = 'text'"), "has to be a `bool`"),
        (list("row = print, selected = 'on'"), "`string`, `int` or `file`"),
        (list("row = print, selected = 'must'"), "make it `optional`"),
        (list("row = print, wrap = true, columns = { { width = 2 } }"), "do not wrap"),
        (list("row = print, columns = { { width = 2, min = 1 } }"), "`columns[1]`"),
        (list("row = print, columns = { { align = 'middle' } }"), "\"left\" or \"right\""),
    ] {
        let said = refused(&piece);
        assert!(said.starts_with("panes/it.lua:14:"), "{piece}\n  said {said}");
        assert!(said.contains(says), "{piece}\n  said {said}");
    }
    for (piece, says) in [
        ("'Files'".to_string(), "`draw` returns a list of what `ui.line`"),
        (format!("{0}, {0}", row("{}")), "two pieces have the id `all`"),
        (row("item.text"), "`row` of `all` for the item 1: a row is a list of parts"),
        (row("{ item.text }"), "`row` of `all` for the item 1: each part of a row is a table"),
        (row("{ { item.text }, { item.none.at } }"), "`row` of `all` for the item 1: panes/it"),
    ] {
        let said = refused(&piece);
        assert!(said.contains(says), "{piece}\n  said {said}");
    }
}

#[test]
fn what_only_shows_the_pane_may_not_change_it_and_may_keep_what_it_worked_out() {
    let typed = Typed::new(&picker(
        "changed = { file = function(view) view.scratch.times = (view.scratch.times or 0) end }",
        "ui.line({ { (function()
           view.scratch.drawn = (view.scratch.drawn or 0) + 1
           return ''
         end)() } }),",
    ));
    assert_eq!(typed.fault(), None);
    for (does, says) in [
        ("view.fields.text = 'x'", "`draw` only says what the pane shows, and may not change it"),
        ("view.focus = 'files'", "`draw` only says"),
        ("view:act('down')", "view:act: `draw` only says"),
        ("view.scratch.files:set({})", "source:set: `draw` only says"),
        ("zeno.list()", "zeno.list: `draw` only says"),
        ("zeno.spawn({ 'true' })", "zeno.spawn: `draw` only says"),
        ("zeno.exec({ 'true' }, { on_exit = print })", "zeno.exec: `draw` only says"),
        ("zeno.after('1s', print)", "zeno.after: `draw` only says"),
        ("zeno.every('1s', print)", "zeno.every: `draw` only says"),
        ("zeno.at(0, print)", "zeno.at: `draw` only says"),
        ("zeno.proc.watch_pid(1, { on_exit = print })", "zeno.proc.watch_pid: `draw` only says"),
    ] {
        let drawn = format!("(function() {does} end)(),");
        let said = Typed::new(&picker("", &drawn)).fault().expect(does);
        assert!(said.contains(says), "{does}\n  said {said}");
    }
}

#[test]
fn a_key_runs_a_function_or_moves_a_list() {
    let typed = Typed::new(&picker(
        "keys = {
           n = 'down', ['cmd+b'] = 'files.bottom',
           G = function(view) view.fields.said = 'G at ' .. view.fields.file end,
           o = function(view) view:act('down') view.fields.said = view.fields.file end,
           p = function(view) view:act('files.nowhere') end,
           t = function(view) view.scratch.files:append({ { path = 'a.rs' } }) end,
           q = 'notes.down',
         },
         changed = { file = function(view) view.scratch.last = view.fields.file end }",
        "ui.line({ { view.scratch.last or '' } }),",
    ));
    assert_eq!(typed.rows()[0], "a.rs", "the list chose its first item after `open`");
    typed.press("n");
    assert_eq!(typed.fields()["file"], "b.rs");
    assert_eq!(typed.rows()[0], "b.rs");
    typed.press("cmd+b");
    assert_eq!(typed.fields()["file"], "c.md");
    typed.press("shift+g");
    assert_eq!(typed.fields()["said"], "G at c.md");
    typed.press("g");
    assert_eq!(typed.press("o"), None);
    assert_eq!(typed.fields()["said"], "b.rs", "the field has moved when `view:act` returns");
    let said = typed.press("p").expect("no list has it");
    assert!(said.contains("view:act: a list has no command `nowhere`"), "{said}");
    let said = typed.press("q").expect("no such list");
    assert!(said.contains("`keys`: there is no list `notes`"), "{said}");
    let said = typed.press("t").expect("it is there already");
    assert!(said.contains("source:append: "), "{said}");
    let updates = typed.shown().updates;
    typed.press("z");
    assert_eq!(typed.shown().updates, updates, "a key that nothing takes does nothing");
}

#[test]
fn an_input_edits_its_field_and_submits_and_cancels() {
    let typed = Typed::new(&picker(
        "changed = { text = function(view) view.fields.said = 'typing ' .. view.fields.text end },
         keys = { i = function(view) view.focus = 'say' end }",
        "ui.input({ id = 'say', field = 'text', prompt = '> ',
           submit = function(view, text) view.fields.said, view.fields.text = 'sent ' .. text, '' end,
           cancel = function(view) view.focus = 'files' end,
         }),",
    ));
    assert_eq!(typed.shown().focus.as_deref(), Some("files"), "the first list has the keys");
    typed.press("i");
    assert_eq!(typed.shown().focus.as_deref(), Some("say"));
    typed.press("j");
    typed.input(RowsInput::Paste("ot".to_string()));
    assert_eq!(typed.fields()["text"], "jot");
    assert_eq!(typed.fields()["said"], "typing jot");
    assert_eq!(typed.rows()[0], "> jot");
    assert!(typed.shown().frame.cursor.is_some());
    typed.press("enter");
    assert_eq!(typed.fields()["text"], "");
    assert_eq!(typed.press("escape"), None);
    assert_eq!(typed.shown().focus.as_deref(), Some("files"));
    typed.input(RowsInput::Click(Under { piece: "say".to_string(), item: None, at_byte: None }));
    assert_eq!(typed.shown().focus.as_deref(), Some("say"));
}

#[test]
fn a_list_filters_by_a_field() {
    let typed = Typed::new(&picker("", ""));
    for chord in ["/", "r", "s"] {
        typed.press(chord);
    }
    assert_eq!(typed.fields()["filter"], "rs");
    let rows = typed.rows();
    assert_eq!(rows[..2], [">a.rs", "b.rs"]);
    assert_eq!(rows.last().map(String::as_str), Some("/rs"));
    typed.press("escape");
    assert_eq!(typed.rows(), [">a.rs", "b.rs", "c.md"]);
}

#[test]
fn the_keys_go_to_a_piece_that_the_same_handler_adds() {
    let typed = Typed::new(&picker(
        "keys = {
           a = function(view) view.fields.said, view.focus = 'asks', 'say' end,
           b = function(view) view.focus = 'nowhere' end,
           c = function(view) view.focus = nil end,
         }",
        "view.fields.said == 'asks' and ui.input({ id = 'say', field = 'text',
           cancel = function(view) view.fields.said = '' end }),",
    ));
    typed.press("a");
    assert_eq!(typed.shown().focus.as_deref(), Some("say"));
    typed.press("escape");
    assert_eq!(typed.shown().focus.as_deref(), Some("files"), "the input is gone");
    let said = typed.press("b").expect("there is no such piece");
    assert!(said.contains("`view.focus`: there is no list or input `nowhere`"), "{said}");
    assert_eq!(typed.shown().focus.as_deref(), Some("files"));
    assert_eq!(typed.press("c"), None);
    assert_eq!(typed.shown().focus.as_deref(), Some("files"), "the first list");
}

#[test]
fn a_saved_focus_whose_piece_is_gone_goes_to_the_first_list() {
    let mut bench = Bench::new();
    let text = picker("", "ui.input({ id = 'say', field = 'text' }),");
    bench.load(&[source(&[("init.lua", ""), ("panes/it.lua", &text)])]);
    let pane = bench.pane("rows");
    for (saved, has) in [("say", "say"), ("gone", "files")] {
        let (code, shown) = start_with_focus(&bench, &pane, json!({}), json!({}), Some(saved));
        let shown = shown.0.lock().unwrap();
        assert_eq!(shown.fault, None);
        assert_eq!(shown.focus.as_deref().unwrap_or(saved), has);
        drop(shown);
        code.tell(Told::Closing { restarts: false });
    }
}

#[test]
fn a_handler_that_fails_leaves_its_lists_and_rows_as_they_were() {
    let typed = Typed::new(&picker(
        "keys = {
           x = function(view)
             view:act('files.down')
             fill(view, { 'x.rs' })
             view.fields.said = 'shows more'
             error('boom', 0)
           end,
           y = function(view)
             fill(view, { 'y.rs' })
             view.fields.said = 'breaks'
           end,
         }",
        "view.fields.said == 'breaks' and ui.line({ 'bare' }),",
    ));
    typed.press("down");
    let before = (typed.rows(), typed.fields());
    assert_eq!(typed.press("x").as_deref(), Some("boom"));
    let said = typed.press("y").expect("a row is wrong");
    assert!(said.contains("write { \"bare\" }"), "{said}");
    assert_eq!((typed.rows(), typed.fields()), before);
    typed.press("down");
    assert_eq!(typed.rows(), ["a.rs", "b.rs", ">c.md"]);
}

#[test]
fn a_filter_that_is_undone_hides_no_item_from_the_next_handler() {
    let typed = Typed::new(&picker(
        "title = function(view) if view.fields.filter == 'b' then error('boom', 0) end end,
         keys = {
           b = function(view) view.fields.filter = 'b' end,
           n = function(view) view.fields.said = #view.scratch.files:items() .. ' items' end,
         }",
        "",
    ));
    assert_eq!(typed.press("b").as_deref(), Some("boom"));
    assert_eq!(typed.press("n"), None);
    assert_eq!(typed.fields()["said"], "3 items");
}

#[test]
fn a_filter_that_is_undone_is_taken_off_a_list_that_was_not_shown() {
    let typed = Typed::new(
        "local ui = require('zeno.ui')
         return { content = 'rows',
           fields = {
             filter = { type = 'string', default = '' },
             said = { type = 'string', default = '' },
           },
           open = function(view)
             view.scratch.names = zeno.list({ key = 'name' })
             view.scratch.names:set({ { name = 'a' }, { name = 'b' } })
           end,
           title = function(view) if view.fields.filter == 'b' then error('boom', 0) end end,
           keys = {
             b = function(view) view.fields.filter = 'b' end,
             n = function(view) view.fields.said = #view.scratch.names:items() .. ' items' end,
           },
           draw = function(view)
             if view.fields.filter == '' then return { ui.line({ { 'no list' } }) } end
             return { ui.list({ id = 'names', source = view.scratch.names, filter = 'filter',
               row = function(item) return { { item.name } } end }) }
           end }",
    );
    assert_eq!(typed.press("b").as_deref(), Some("boom"));
    assert_eq!(typed.press("n"), None);
    assert_eq!(typed.fields()["said"], "2 items");
}

/// Two lists, and above them a line with the one that has the keys.
#[test]
fn what_is_drawn_has_the_focus_there_is() {
    let typed = Typed::new(
        "local ui, lists = require('zeno.ui'), {}
         local function list(id)
           return ui.list({ id = id, source = lists[id], height = 1,
             row = function(item) return { { item.name } } end })
         end
         return { content = 'rows',
           fields = { said = { type = 'string', default = '' } },
           open = function(view)
             for _, id in ipairs({ 'a', 'b' }) do
               lists[id] = zeno.list()
               lists[id]:set({ { name = id } })
             end
           end,
           keys = { f = function(view) view.fields.said = view.focus end },
           draw = function(view)
             return { ui.line({ { view.focus or 'none' } }), list('a'), list('b') }
           end }",
    );
    assert_eq!(typed.rows(), ["a", "a", "b"]);
    typed.press("tab");
    assert_eq!(typed.rows(), ["b", "a", "b"]);
    typed.press("f");
    assert_eq!(typed.fields()["said"], "b");
}

#[test]
fn a_focus_that_moves_with_each_draw_is_a_mistake() {
    let typed = Typed::new(
        "local ui, list = require('zeno.ui'), nil
         return { content = 'rows',
           open = function(view) list = zeno.list() end,
           draw = function(view)
             return { ui.list({ id = view.focus == 'a' and 'b' or 'a', source = list,
               row = function(item) return {} end }) }
           end }",
    );
    let said = typed.fault().expect("no list keeps the keys");
    assert!(said.contains("the focus keeps changing"), "{said}");
}

#[test]
fn a_key_that_moves_a_list_draws_once() {
    let typed = Typed::new(
        "local ui, list, drawn, rows = require('zeno.ui'), nil, 0, 0
         return { content = 'rows',
           fields = {
             at = { type = 'int', optional = true },
             said = { type = 'string', default = '' },
           },
           open = function(view)
             list = zeno.list()
             list:set({ { text = 'one' }, { text = 'two' }, { text = 'three' } })
           end,
           keys = { n = function(view) view.fields.said = drawn .. ' and ' .. rows end },
           draw = function(view)
             drawn = drawn + 1
             return { ui.list({ id = 'list', source = list, selected = 'at',
               row = function(item) rows = rows + 1 return { { item.text } } end }) }
           end }",
    );
    let counted = || {
        typed.press("n");
        let said = typed.fields()["said"].as_str().unwrap().to_string();
        let (drawn, rows) = said.split_once(" and ").unwrap();
        (drawn.parse::<usize>().unwrap(), rows.parse::<usize>().unwrap())
    };
    let (drawn, rows) = counted();
    let frames = typed.shown().frames;
    typed.press("down");
    assert_eq!(typed.shown().frames, frames + 1);
    // `n` draws once as well.
    assert_eq!(counted(), (drawn + 2, rows + 2 * 3));
}

#[test]
fn a_pane_whose_rows_keep_failing_stops_and_keeps_its_last_rows() {
    let typed = Typed::new(&picker(
        "keys = { b = function(view) view.scratch.files:append({ { path = 'd', bad = true } }) end }",
        "",
    )
    .replace("{ { item.path } }", "{ { item.bad and item.path.none.at or item.path } }"));
    let mut said = Vec::new();
    while typed.fault().is_none() && said.len() < 20 {
        said.push(typed.press("b").unwrap_or_default());
    }
    assert!(said[0].contains("`row` of `files` for the item \"d\""), "{said:?}");
    assert_eq!(said.len(), 5);
    assert!(typed.fault().unwrap().contains("for the item \"d\""));
    assert_eq!(typed.rows(), [">a.rs", "b.rs", "c.md"]);
}

#[test]
fn an_item_is_found_by_its_key() {
    let typed = Typed::new(
        "local ui, given, files = require('zeno.ui'), nil, nil
         return { content = 'rows',
           fields = { said = { type = 'string', default = '' } },
           open = function(view)
             given = zeno.list({ key = 'id' })
             given:set({ { id = 'a', text = 'first' }, { id = 'b' } })
             files = zeno.fs.open_list('~/work')
           end,
           keys = {
             a = function(view)
               local name = files:get(zeno.fs.file('~/work/notes.md')).name
               view.fields.said = given:get('a').text .. ' ' .. tostring(given:get('c')) .. ' ' .. name
             end,
             b = function(view) given:get({}) end,
             c = function(view) files:set({}) end,
             d = function(view) given:get(files:get(zeno.fs.file('~/work/gone')) or 'b').id = 'z' end,
           },
           draw = function(view) return {
             ui.list({ id = 'files', source = files,
               row = function(item) return { { item.name } } end }),
           } end }",
    );
    assert_eq!(typed.fault(), None);
    write_empty(&typed.bench.host, "~/work/notes.md");
    assert_eq!(typed.rows(), ["notes.md"]);
    assert_eq!(typed.press("a"), None);
    assert_eq!(typed.fields()["said"], "first nil notes.md");
    let said = typed.press("b").expect("a table is no key");
    assert!(said.contains("source:get: an item's key is a string"), "{said}");
    let said = typed.press("c").expect("files are not set");
    assert!(said.contains("source:set: only a list made with `zeno.list` takes items"), "{said}");
    assert_eq!(typed.press("d"), None, "the item is a copy");
}

fn key(chord: &str) -> RowsInput {
    RowsInput::Key(Chord::parse(chord).unwrap().pressed())
}

/// A list that has its items five seconds after the pane opened, and keys that say what they act on.
const SLOW: &str = "return { content = 'rows',
  fields = { file = { type = 'string', optional = true }, said = { type = 'string', default = '' } },
  open = function(view)
    view.scratch.files = zeno.list({ key = 'path' })
    zeno.after('5s', function()
      view.scratch.files:set({ { path = 'a' }, { path = 'b' }, { path = 'c' } })
    end)
  end,
  keys = {
    enter = function(view) view.fields.said = view.fields.said .. tostring(view.fields.file) .. ';' end,
    h = function(view) view.fields.said = view.fields.said .. 'up;' end,
  },
  draw = function(view)
    return { require('zeno.ui').list({
      id = 'files', source = view.scratch.files, selected = 'file',
      row = function(file) return { { file.path } } end,
    }) }
  end }";

#[test]
fn a_key_after_a_move_waits_until_the_list_has_loaded() {
    let mut typed = Typed::new(SLOW);
    typed.press("h");
    assert_eq!(typed.fields()["said"], "up;", "no move went before it");
    for key in ["j", "enter", "j", "enter"] {
        typed.press(key);
    }
    assert_eq!(typed.fields()["said"], "up;");
    typed.bench.advance(Duration::from_secs(5));
    assert_eq!(typed.fields()["said"], "up;b;c;");
}

#[test]
fn a_move_in_a_list_that_has_yet_to_load_begins_at_the_saved_item() {
    let mut typed = Typed::with(SLOW, json!({}), json!({ "file": "b" }));
    for key in ["j", "enter"] {
        typed.press(key);
    }
    assert_eq!((&typed.fields()["file"], &typed.fields()["said"]), (&json!("b"), &json!("")));
    typed.bench.advance(Duration::from_secs(5));
    assert_eq!((&typed.fields()["file"], &typed.fields()["said"]), (&json!("c"), &json!("c;")));
}

#[test]
fn a_key_gets_through_when_the_one_before_it_has_waited_long() {
    let mut typed = Typed::new(SLOW);
    typed.press("j");
    typed.press("enter");
    typed.bench.advance(Duration::from_millis(1_900));
    typed.press("h");
    assert_eq!(typed.fields()["said"], "");
    typed.bench.advance(Duration::from_millis(100));
    typed.press("h");
    assert_eq!(typed.fields()["said"], "up;", "those that waited are dropped");
    typed.bench.advance(Duration::from_secs(5));
    assert_eq!(typed.fields()["said"], "up;");
    assert_eq!(typed.fields()["file"], "a", "and so is the move");
}

#[test]
fn keys_that_wait_for_a_list_never_fill_the_pane_s_queue() {
    let typed = Typed::new(SLOW);
    typed.press("j");
    typed.press("enter");
    for _ in 0..600 {
        typed.press("h");
    }
    let said = typed.fields()["said"].as_str().unwrap().to_string();
    assert!(said.starts_with("up;"), "they stopped waiting, whatever the clock says");
}

#[test]
fn a_key_that_waited_and_was_dropped_is_not_said_to_be_done() {
    let mut typed = Typed::new(SLOW);
    typed.press("j");
    let became = typed.sends(vec![key("enter")]);
    typed.bench.advance(Duration::from_secs(2));
    assert_eq!(*became.lock().unwrap(), None, "it waits");
    typed.press("h");
    assert_eq!(*became.lock().unwrap(), Some(Ended::Dropped));
}

#[test]
fn a_return_sent_with_a_move_that_is_undone_is_not_done() {
    let typed = Typed::new(&picker(
        "title = function(view) if view.fields.file == 'b.rs' then error('boom', 0) end end,
         keys = { enter = function(view) view.fields.said = view.fields.file end },",
        "",
    ));
    let became = typed.sends(vec![key("down"), key("enter")]);
    assert_eq!((&typed.fields()["file"], &typed.fields()["said"]), (&json!("a.rs"), &json!("")));
    assert_eq!(*became.lock().unwrap(), Some(Ended::Undone));
}

#[test]
fn a_return_sent_with_a_text_that_fails_is_not_done() {
    let typed = Typed::new(&picker(
        "title = function(view) if view.fields.text == 'bad' then error('boom', 0) end end,
         open = function(view)
           view.scratch.files = zeno.list()
           view.focus = 'say'
         end,",
        "ui.input({ id = 'say', field = 'text',
           submit = function(view, text) view.fields.said = 'sent ' .. text end }),",
    ));
    let became = typed.sends(vec![RowsInput::Text("bad".to_string()), key("enter")]);
    assert_eq!((&typed.fields()["text"], &typed.fields()["said"]), (&json!(""), &json!("")));
    assert_eq!(*became.lock().unwrap(), Some(Ended::Undone));
}

/// As `SLOW`, with an input above the list. A timer gives that the keys a second after the pane
/// opened, and so does `i`.
const SLOW_BELOW_AN_INPUT: &str = "local ui, files = require('zeno.ui'), nil
  local function say(view, what) view.fields.said = view.fields.said .. what .. ';' end
  return { content = 'rows',
    fields = {
      file = { type = 'string', optional = true },
      said = { type = 'string', default = '' },
      text = { type = 'string', default = '' },
    },
    open = function(view)
      files = zeno.list({ key = 'path' })
      zeno.after('1s', function() view.focus = 'say' end)
      zeno.after('5s', function() files:set({ { path = 'a' }, { path = 'b' } }) end)
    end,
    keys = {
      enter = function(view) say(view, view.fields.file) end,
      i = function(view) view.focus = 'say' end,
    },
    drop = function(view, files) say(view, files[1].path) end,
    draw = function(view) return {
      ui.input({ id = 'say', field = 'text',
        submit = function(view, text) say(view, 'sent ' .. text) end }),
      ui.list({ id = 'files', source = files, selected = 'file',
        row = function(file) return { { file.path } } end }),
    } end }";

#[test]
fn a_key_that_waits_keeps_its_meaning_when_an_input_gets_the_keys() {
    let mut typed = Typed::new(SLOW_BELOW_AN_INPUT);
    for key in ["j", "enter"] {
        typed.press(key);
    }
    let later = typed.sends(vec![key("enter"), RowsInput::Text("not this".to_string())]);
    typed.input(RowsInput::Drop(Dropped { files: files(&["/one"]), list: None, item: None }));
    typed.bench.advance(Duration::from_secs(1));
    assert_eq!(typed.shown().focus.as_deref(), Some("say"));
    assert_eq!(*later.lock().unwrap(), Some(Ended::Dropped), "they were meant for the list");
    typed.input(RowsInput::Text("this".to_string()));
    typed.bench.advance(Duration::from_secs(4));
    assert_eq!(
        (&typed.fields()["said"], &typed.fields()["text"]),
        (&json!("b;/one;"), &json!("this"))
    );
}

#[test]
fn what_is_typed_after_a_key_that_waits_goes_where_that_key_takes_it() {
    let mut typed = Typed::new(&SLOW_BELOW_AN_INPUT.replace("'1s'", "'1h'"));
    typed.press("j");
    typed.press("i");
    typed.input(RowsInput::Text("fig".to_string()));
    typed.bench.advance(Duration::from_secs(5));
    assert_eq!((&typed.fields()["file"], &typed.fields()["text"]), (&json!("b"), &json!("fig")));
}

#[test]
fn a_return_that_waits_is_dropped_with_its_input() {
    let text = SLOW_BELOW_AN_INPUT
        .replace("enter = function", "e = function")
        .replace("view.focus = 'say' end)\n", "view.fields.text = 'no input' end)\n")
        .replace(
            "draw = function(view) return {",
            "draw = function(view)
               if view.fields.text == 'no input' then
                 return { ui.list({ id = 'files', source = files, selected = 'file',
                   row = function(file) return { { file.path } } end }) }
               end
               return {",
        );
    let mut typed = Typed::new(&text);
    typed.press("j");
    typed.press("tab");
    assert_eq!(typed.shown().focus.as_deref(), Some("say"));
    let ended = typed.sends(vec![key("enter")]);
    typed.bench.advance(Duration::from_secs(1));
    assert_eq!(*ended.lock().unwrap(), Some(Ended::Dropped));
    typed.bench.advance(Duration::from_secs(4));
    assert_eq!((&typed.fields()["file"], &typed.fields()["said"]), (&json!("b"), &json!("")));
}

#[test]
fn each_key_that_waits_has_its_own_two_seconds() {
    let another = "keys = {
      r = function(view)
        view.scratch.files = zeno.list({ key = 'path' })
        zeno.after('3s', function() view.scratch.files:set({ { path = 'b' }, { path = 'c' } }) end)
      end,";
    let text = SLOW.replace("'5s'", "'1500ms'").replace("keys = {", another);
    let mut typed = Typed::new(&text);
    typed.press("j");
    typed.press("r");
    typed.bench.advance(Duration::from_secs(1));
    typed.press("j");
    typed.press("enter");
    typed.bench.advance(Duration::from_millis(1_500));
    typed.press("h");
    assert_eq!(typed.fields()["said"], "", "Return has waited for 1.5 seconds");
    typed.bench.advance(Duration::from_secs(2));
    assert_eq!(typed.fields()["said"], "c;up;");
}

#[test]
fn a_list_gives_its_items_by_position() {
    let typed = Typed::new(
        &picker(
            "keys = {
           a = function(view) say(view, view.scratch.files:items()) end,
           b = function(view) say(view, view.scratch.files:items(2, 1)) end,
           c = function(view) say(view, view.scratch.files:items(3, 2)) end,
           h = function(view) say(view, view.scratch.files:items(9)) end,
           d = function(view) view.fields.filter = 'rs' end,
           e = function(view) view.scratch.files:items(0) end,
           f = function(view) view.scratch.files:items(1, 513) end,
           g = function(view) view.scratch.files:items(1.5) end,
         }",
            "",
        )
        .replace(
            "return { content",
            "function say(view, items)
           local names = {}
           for i, item in ipairs(items) do names[i] = item.path end
           view.fields.said = table.concat(names, ' ')
         end
         return { content",
        ),
    );
    let said = |key: &str| {
        assert_eq!(typed.press(key), None);
        typed.fields()["said"].clone()
    };
    assert_eq!(said("a"), "a.rs b.rs c.md");
    assert_eq!(said("b"), "b.rs");
    assert_eq!(said("c"), "c.md");
    assert_eq!(said("h"), "");
    said("d");
    assert_eq!(said("a"), "a.rs b.rs", "those that the filter leaves");
    for (key, wrong) in [
        ("e", "`from` is a whole number, 1 or more"),
        ("f", "`count` is a whole number, 1 to 512"),
        ("g", "`from` is a whole number, 1 or more"),
    ] {
        let said = typed.press(key).expect("a number is wrong");
        assert!(said.contains(&format!("source:items: {wrong}")), "{said}");
    }
}

/// What Zeno hands out to read, such as its windows, is read-only.
#[test]
fn a_list_takes_items_that_are_read_only() {
    let bench = Bench::new();
    let window = |id: &str| Window {
        id: id.to_string(),
        title: None,
        open: true,
        active_tab: None,
        frame: None,
        display: None,
        full_screen: false,
        sidebar: true,
        sidebar_width_points: None,
        floating: Vec::new(),
        tabs: Vec::new(),
    };
    bench.host.recorded().world.workspace.windows = vec![window("window-1"), window("window-2")];
    let text = "return { content = 'rows',
      open = function(view)
        view.scratch.windows = zeno.list({ key = 'id' })
        view.scratch.windows:set(zeno.windows())
      end,
      draw = function(view)
        return { require('zeno.ui').list({
          id = 'windows', source = view.scratch.windows,
          row = function(window) return { { window.id } } end,
        }) }
      end }";
    let typed = Typed::in_bench(bench, text, json!({}), json!({}));
    assert_eq!(typed.fault(), None);
    assert_eq!(typed.rows(), ["window-1", "window-2"]);
}

#[test]
fn a_job_waits_for_the_items_of_a_list_of_files() {
    let typed = Typed::new(
        "local ui, files = require('zeno.ui'), nil
         return { content = 'rows',
           fields = { said = { type = 'string', default = '' } },
           open = function(view) files = zeno.fs.open_list('~/work') end,
           keys = {
             a = function(view)
               view:load('names', function()
                 local items, why = files:items(1, 2)
                 view.fields.said = items and items[1].name .. ' ' .. #items or why
               end)
             end,
             b = function(view) files:items() end,
           },
           draw = function(view) return {
             ui.list({ id = 'files', source = files, row = function(item) return { { item.name } } end }),
           } end }",
    );
    let host = &typed.bench.host;
    for name in ["a", "b", "c"] {
        write_empty(host, &format!("~/work/{name}"));
    }
    assert_eq!(typed.press("a"), None);
    assert_eq!(typed.fields()["said"], "a 2");
    let said = typed.press("b").expect("a key may not wait");
    assert!(said.contains("source:items waits, so call it in a load"), "{said}");
    assert_eq!(typed.fault(), None);
}

/// A type whose list has the lines of a program that key `x` starts. `options` are more of
/// `zeno.spawn`'s, and `list` of `zeno.list`'s.
fn printer(options: &str, list: &str) -> String {
    format!(
        "local ui, lines = require('zeno.ui'), nil
         return {{ content = 'rows',
           fields = {{ said = {{ type = 'string', default = '' }} }},
           open = function(view) lines = zeno.list({{ {list} }}) end,
           keys = {{
             x = function(view)
               local started, why = zeno.spawn({{ 'build' }}, {{ into = lines, {options} }})
               if not started then error(why, 0) end
             end,
             b = function(view) lines:append({{ {{ text = 'mine' }} }}) error('boom', 0) end,
           }},
           draw = function(view) return {{
             ui.list({{ id = 'lines', source = lines, empty = 'Nothing',
               row = function(line) return {{ {{ line.text }} }} end }}),
           }} end }}"
    )
}

/// Has the program that starts next print `texts`, one after another, and then end.
fn prints(typed: &Typed, texts: &[&str]) {
    let output = |text: &&str| {
        let output = SpawnFixtureEvent::Output(OutputStream::Stdout, text.as_bytes().to_vec());
        (Duration::ZERO, output)
    };
    let exit = (Duration::ZERO, SpawnFixtureEvent::Exit(SpawnExit::default()));
    typed.bench.host.expect_spawn(texts.iter().map(output).chain([exit]).collect());
}

fn run_programs(typed: &mut Typed) {
    while let Some(event) = typed.bench.host.take_process() {
        typed.bench.runtime.process_event(event);
    }
}

#[test]
fn a_program_prints_into_a_list() {
    let mut typed = Typed::new(&printer(
        "on_exit = function() lines:append({ { text = 'ended' } }) end",
        "text = 'text'",
    ));
    let many = (1..=500).map(|line| format!("line {line}")).collect::<Vec<_>>().join("\n") + "\n";
    prints(&typed, &[&many, "twice\r\ntwice\r\n", "no newline"]);
    assert_eq!(typed.press("x"), None);
    let frames = typed.shown().frames;
    run_programs(&mut typed);
    assert_eq!(typed.fault(), None);
    let rows = typed.rows();
    assert_eq!((rows[0].as_str(), rows[1].as_str()), ("line 1", "line 2"));
    assert!(typed.shown().frames - frames <= 4, "drawn {} times", typed.shown().frames - frames);
    typed.press("end");
    let rows = typed.rows();
    let last: Vec<_> = rows.iter().rev().take(5).rev().map(String::as_str).collect();
    assert_eq!(last, ["line 500", "twice", "twice", "no newline", "ended"]);

    assert_eq!(typed.press("b").as_deref(), Some("boom"));
    assert_eq!(typed.rows(), rows, "a handler that fails takes back only what it did itself");
}

#[test]
fn a_program_that_prints_nothing_leaves_an_empty_list() {
    let mut typed = Typed::new(&printer("", ""));
    assert_eq!(typed.rows(), ["Loading"]);
    prints(&typed, &[]);
    typed.press("x");
    assert_eq!(typed.rows(), ["Loading"]);
    run_programs(&mut typed);
    assert_eq!(typed.rows(), ["Nothing"]);
}

#[test]
fn a_program_is_stopped_when_its_list_is_full() {
    let limits = || Limits { pane_lists_bytes: 4_000, ..Limits::default() };
    let text = format!("{}\n", "x".repeat(400));
    let many: Vec<_> = std::iter::repeat_n(text.as_str(), 40).collect();

    let mut typed = Typed::within(limits(), &printer("", ""));
    prints(&typed, &many);
    typed.press("x");
    run_programs(&mut typed);
    assert_eq!(typed.bench.host.spawn_stops()[0].1, "list_full");
    let said = typed.shown().notice.clone().expect("the pane says why");
    assert!(said.contains("the list it prints into is full"), "{said}");
    assert!(said.contains("`max_items`"), "{said}");

    let mut typed = Typed::within(limits(), &printer("", "max_items = 3"));
    prints(&typed, &many);
    typed.press("x");
    run_programs(&mut typed);
    assert_eq!(typed.bench.host.spawn_stops(), []);
    assert_eq!(typed.rows().len(), 3);
}

#[test]
fn what_a_program_cannot_print_into_is_refused() {
    for (options, list, wrong) in [
        ("on_lines = function() end", "", "lines go `into` a list or to on_lines, not both"),
        ("", "key = 'text'", "into takes a list without a `key`"),
        ("into = 'lines'", "", "into is a list from `zeno.list`, and was given a string"),
        ("into = zeno.fs.open_list('~/work')", "", "into is a list from `zeno.list`"),
    ] {
        let typed = Typed::new(&printer(options, list));
        let said = typed.press("x").unwrap_or_else(|| panic!("`{options}` `{list}` is taken"));
        assert!(said.contains(wrong), "{said}");
        assert_eq!(typed.bench.host.spawn_requests().len(), 0);
    }
}

/// A person types ahead of a list that has yet to hear from its machine.
#[test]
fn a_key_after_a_move_acts_on_the_row_the_move_ends_on() {
    let typed = Typed::new(
        "local ui, files = require('zeno.ui'), nil
         return { content = 'rows',
           fields = {
             file = { type = 'file', optional = true },
             filter = { type = 'string', default = '' },
             said = { type = 'string', default = '' },
           },
           open = function(view) files = zeno.fs.open_list('~/work') end,
           keys = {
             enter = function(view)
               view.fields.said = view.fields.said .. files:get(view.fields.file).name .. ' '
             end,
             x = function(view) view.fields.said = view.fields.said .. 'x ' end,
           },
           draw = function(view) return {
             ui.list({ id = 'files', source = files, selected = 'file', filter = 'filter',
               row = function(item) return { { item.name } } end }),
           } end }",
    );
    let host = &typed.bench.host;
    for file in 1..=200 {
        write_empty(host, &format!("~/work/f{file:03}"));
    }
    let said = || typed.fields()["said"].clone();

    host.hold_list_answers(true);
    typed.press("down");
    typed.press("enter");
    assert_eq!(said(), "f002 ", "the list has that item already");

    typed.press("end");
    typed.press("enter");
    typed.press("x");
    assert_eq!(said(), "f002 ", "the last item has still to come, and the keys keep their order");
    host.hold_list_answers(false);
    assert_eq!(said(), "f002 f200 x ");

    host.hold_list_answers(true);
    typed.press("/");
    typed.input(RowsInput::Text("f150".into()));
    typed.press("enter");
    typed.press("enter");
    assert_eq!(said(), "f002 f200 x ");
    host.hold_list_answers(false);
    assert_eq!(said(), "f002 f200 x f150 ");

    host.hold_list_answers(true);
    for key in ["/", "backspace", "enter", "down", "enter"] {
        typed.press(key);
    }
    host.hold_list_answers(false);
    assert_eq!(said(), "f002 f200 x f150 f151 ", "the one after the first that the filter leaves");
}

pub(crate) fn write_empty(host: &RecordingHost, path: &str) {
    host.write_file(path, b"", WriteFile { create_parents: true, ..WriteFile::default() }).unwrap();
}

/// The daemon's side of a pane in whose directory three files are written while its first handler
/// ends.
struct Busy {
    shown: Recorder,
    host: RecordingHost,
}

impl Sink for Busy {
    fn update(&self, update: Update) -> bool {
        let is_first = self.shown.0.lock().unwrap().frames == 0;
        let holds = self.shown.update(update);
        for name in ["a", "b", "c"].into_iter().filter(|_| is_first) {
            write_empty(&self.host, &format!("~/work/{name}"));
        }
        holds
    }

    fn failed(&self, why: String) -> bool {
        self.shown.failed(why)
    }
}

#[test]
fn a_pane_draws_once_for_all_that_its_lists_have_new() {
    let mut bench = Bench::new();
    let text = "local ui, files = require('zeno.ui'), nil
         return { content = 'rows',
           open = function(view) files = zeno.fs.open_list('~/work') end,
           draw = function(view) return {
             ui.list({ id = 'files', source = files,
               row = function(item) return { { item.name } } end }),
           } end }";
    bench.load(&[source(&[("init.lua", ""), ("panes/it.lua", text)])]);
    let pane = bench.pane("rows");
    let types = bench.runtime.pane_types().expect("every type has been read");
    let busy = Arc::new(Busy { shown: Recorder::default(), host: bench.host.clone() });
    let code = types[0].code.as_ref().unwrap();
    let code = code.start(&pane.id, Arc::clone(&busy) as Arc<dyn Sink>);
    let size = Some(Size { cols: 80, rows: 24 });
    code.tell(Told::Open {
        args: JsonMap::new(),
        fields: JsonMap::new(),
        focus: None,
        size,
        on_screen: true,
    });
    let shown = busy.shown.0.lock().unwrap();
    assert_eq!(shown.fault, None);
    assert_eq!(shown.frame.parts[0].rows.len(), 3);
    assert_eq!(shown.frames, 2, "one for `open` and one for the three files");
}

#[test]
fn a_new_size_is_drawn_for() {
    let typed = Typed::new(&picker("", "view.size.cols > 40 and ui.line({ { 'wide' } }),"));
    assert_eq!(typed.rows()[0], "wide");
    typed.code.tell(Told::Resized(Size { cols: 30, rows: 24 }));
    assert_eq!(typed.rows(), [">a.rs", "b.rs", "c.md"]);
}

/// A type hears of the item that the wheel ends on and of none on the way, since it may load each.
#[test]
fn one_turn_of_the_wheel_changes_the_selection_once() {
    let typed = Typed::new(
        "local ui, heard = require('zeno.ui'), ''
         return { content = 'rows',
           fields = {
             at = { type = 'int', default = 40 },
             said = { type = 'string', default = '' },
           },
           open = function(view)
             view.scratch.lines = zeno.list()
             local lines = {}
             for at = 1, 40 do lines[at] = { text = ('x'):rep(300) } end
             view.scratch.lines:set(lines)
           end,
           changed = { at = function(view) heard = heard .. view.fields.at .. ' ' end },
           keys = { n = function(view) view.fields.said = heard end },
           draw = function(view)
             return { ui.list({ id = 'lines', source = view.scratch.lines, selected = 'at',
               wrap = true, row = function(item) return { { item.text } } end }) }
           end }",
    );
    typed.input(RowsInput::Wheel { piece: "lines".into(), rows: -20 });
    let at = typed.fields()["at"].to_string();
    typed.press("n");
    assert_eq!(typed.fields()["said"], format!("{at} "));
}

#[test]
fn what_a_type_s_lists_hold_is_limited() {
    let limits = Limits { pane_lists_bytes: 2_000, ..Limits::default() };
    let typed = Typed::within(
        limits,
        &picker("keys = { b = function(view) fill(view, { ('x'):rep(4000) }) end }", ""),
    );
    let said = typed.press("b").expect("too much");
    assert!(said.contains("source:set"), "{said}");
    assert_eq!(typed.rows(), [">a.rs", "b.rs", "c.md"]);
}

/// A table that is given many times takes little of Lua's memory, and would be copied each time.
#[test]
fn what_is_given_many_times_over_counts_each_time() {
    let typed = Typed::new(
        "local ui, long = require('zeno.ui'), ('x'):rep(128 * 1024)
         local function many(what)
           local all = {}
           for at = 1, 1000 do all[at] = what end
           return all
         end
         return { content = 'rows',
           fields = { shows = { type = 'string', default = '' } },
           open = function(view) view.scratch.list = zeno.list({ max_items = 1 }) end,
           keys = {
             s = function(view) view.scratch.list:set(many({ text = long })) end,
             a = function(view) view.scratch.list:append(many({ text = long })) end,
             l = function(view) view.fields.shows = 'lines' end,
             i = function(view) view.fields.shows = 'inputs' end,
             p = function(view) view.fields.shows = 'parts' end,
             f = function(view) view.fields.shows = 'files' end,
             o = function(view) end,
             m = function(view)
               local made = {}
               for at = 1, 1000 do made[at] = ui.line({ { long } }) end
             end,
             r = function(view)
               view.fields.shows = 'rows'
               view.scratch.list:set({ { text = 'one' } })
             end,
           },
           draw = function(view)
             if view.fields.shows == 'lines' then return many(ui.line({ { long } })) end
             if view.fields.shows == 'files' then
               return many(ui.line({ { 'a file' }, file = { daemon = long, path = '/a' } }))
             end
             if view.fields.shows == 'inputs' then
               return many(ui.input({ id = long, field = 'shows' }))
             end
             if view.fields.shows == 'parts' then
               local parts = many({ long })
               parts[1000] = 1
               return { ui.line(parts) }
             end
             return { ui.list({ id = 'list', source = view.scratch.list, empty = 'Nothing',
               row = function() return many({ long }) end }) }
           end }",
    );
    for (key, says) in [
        ("s", "source:set: these items take more than the 64 MiB"),
        ("a", "source:append: these items take more than the 64 MiB"),
        ("l", "`draw` returned more than 16 MiB"),
        ("i", "`draw` returned more than 16 MiB"),
        ("f", "`draw` returned more than 16 MiB"),
        ("p", "a row takes more than 16 MiB"),
        ("m", "ui.line: all that this made takes more than 16 MiB"),
        ("r", "a row takes more than 16 MiB"),
    ] {
        let said = typed.press(key).unwrap_or_else(|| panic!("`{key}` is too much"));
        assert!(said.contains(says), "{key}: {said}");
        // A type stops once `draw` has failed five times in a row.
        assert_eq!(typed.press("o"), None);
    }
}

#[test]
fn a_field_that_fills_a_very_tall_pane_counts_for_each_row() {
    let typed = Typed::new(
        "local ui = require('zeno.ui')
         return { content = 'rows',
           fields = { text = { type = 'string', default = ('x'):rep(60 * 1024) } },
           draw = function()
             local inputs = {}
             for at = 1, 400 do inputs[at] = ui.input({ id = 'i' .. at, field = 'text' }) end
             return inputs
           end }",
    );
    assert_eq!(typed.rows().len(), 24);
    typed.code.tell(Told::Resized(Size { cols: 80, rows: 400 }));
    let said = typed.shown().notice.clone().expect("23 MiB of text is too much");
    assert!(said.contains("take more than 16 MiB"), "{said}");
}

#[test]
fn each_function_may_make_as_much() {
    let typed = Typed::new(
        "local ui, long = require('zeno.ui'), ('x'):rep(1024 * 1024)
         local function make()
           for at = 1, 9 do ui.line({ { long } }) end
         end
         return { content = 'rows',
           fields = { at = { type = 'int', default = 0 } },
           changed = { at = make },
           keys = { n = function(view) make() view.fields.at = 1 end },
           draw = function() make() return {} end }",
    );
    assert_eq!(typed.press("n"), None);
    assert_eq!(typed.fields()["at"], 1);
}

/// The guide's example of a type that draws rows.
#[test]
fn the_type_in_the_guide_goes_through_directories() {
    let guide = include_str!("../../../../docs/lua-plugins.md");
    let blocks = guide.split("```lua\n").skip(1).filter_map(|rest| rest.split("```").next());
    let [text] =
        blocks.filter(|block| block.contains("content = \"rows\"")).collect::<Vec<_>>()[..]
    else {
        panic!("one whole type that draws rows");
    };
    let bench = Bench::new();
    let machine = "local".to_string();
    for path in ["~/work/src/main.rs", "~/work/notes.md"] {
        write_empty(&bench.host, path);
    }
    let home = bench.host.recorded().world.machine.home.clone();
    let args = json!({ "directory": { "daemon": machine, "path": format!("{home}/work") } });
    let typed = Typed::in_bench(bench, text, args, json!({}));
    assert_eq!(typed.fault(), None);
    let resize = |cols| typed.code.tell(Told::Resized(Size { cols, rows: 24 }));
    resize(39);
    let work = format!("{home}/work");
    assert_eq!(typed.rows(), [work.as_str(), ">src", "notes.md"]);
    let spans = |row: usize| typed.shown().frame.parts[1].rows[row].row.spans[0].clone();
    assert!(spans(0).style.fg.is_some() && spans(1).style.fg.is_none());
    typed.press("enter");
    assert_eq!(typed.rows(), [format!("{work}/src").as_str(), ">main.rs"]);
    typed.press("enter");
    typed.press("backspace");
    assert_eq!(typed.rows(), [work.as_str(), ">src", "notes.md"]);
    for chord in ["/", "n"] {
        typed.press(chord);
    }
    assert_eq!(typed.rows()[1], ">notes.md");

    resize(40);
    assert!(typed.rows()[1].ends_with("  0 B"), "{:?}", typed.rows());
}

fn files(paths: &[&str]) -> Vec<FileRef> {
    let file = |path: &&str| FileRef {
        daemon: "d9".to_string(),
        path: (*path).to_string(),
        ..FileRef::default()
    };
    paths.iter().map(file).collect()
}

/// What files dropped on a row of `frame` are told as, if its item is still there.
fn on_row(frame: &Frame, row: u16) -> Option<Dropped> {
    frame.dropped(files(&["/one"]), frame.under((row, 0), SIZE, one_cell_each))
}

const SAYS_WHAT_IT_TOOK: &str = "drop = function(view, files, target)
    local on = target and target.path or 'nothing'
    view.fields.said = view.fields.said .. files[1].daemon .. files[1].path .. ' on ' .. on .. '; '
    if on == 'c.md' then view:fail('c.md takes none') end
  end,
  keys = { x = function(view) view.fields.said = view.fields.said .. 'x; ' end },";

#[test]
fn files_dropped_on_rows_come_with_the_item_under_them() {
    let typed = Typed::new(&picker(SAYS_WHAT_IT_TOOK, ""));
    let drop_on = |row| {
        let dropped = on_row(&typed.shown().frame, row).expect("the item is there");
        typed.input(RowsInput::Drop(dropped))
    };
    assert_eq!(drop_on(1), None);
    typed.press("x");
    assert_eq!(drop_on(20), None);
    assert_eq!(typed.fields()["said"], "d9/one on b.rs; x; d9/one on nothing; ");
    assert_eq!(typed.fields()["file"], "a.rs", "the selection stays where it was");

    assert_eq!(drop_on(2).as_deref(), Some("c.md takes none"));
    assert_eq!(typed.fields()["said"], "d9/one on b.rs; x; d9/one on nothing; ", "it is undone");
    assert_eq!(typed.fault(), None);
}

#[test]
fn files_dropped_on_an_item_that_has_just_gone_are_nobody_s() {
    let more = "keys = { r = function(view) fill(view, { 'b.rs' }) end },";
    let typed = Typed::new(&picker(more, ""));
    let drawn = typed.shown().frame.clone();
    typed.press("r");
    assert_eq!(on_row(&drawn, 0), None);
    let item = on_row(&drawn, 1).expect("b.rs is still there").item.expect("an item");
    assert_eq!(item.key().to_json(), "b.rs");
}

#[test]
fn a_row_that_wraps_goes_on_under_its_text() {
    let long = "x".repeat(100);
    let text = format!(
        "local ui, list = require('zeno.ui'), nil
         return {{ content = 'rows',
           open = function() list = zeno.list() list:set({{ {{ text = '{long}' }} }}) end,
           draw = function() return {{ ui.list({{ id = 'text', source = list, wrap = true,
             row = function(item)
               return {{ left = {{ {{ '   1 ', dim = true }} }}, {{ item.text }} }}
             end }}) }} end }}"
    );
    let typed = Typed::new(&text);
    assert_eq!(typed.fault(), None);
    let under = format!("     {}", "x".repeat(25));
    assert_eq!(typed.rows(), [format!("   1 {}", "x".repeat(75)), under]);
}

#[test]
fn a_line_can_lose_its_beginning_rather_than_its_end() {
    let path = format!("/home/{}/file.rs", "directory/".repeat(10));
    let drawn = |more: &str| {
        let line = format!("ui.line({{ {{ '{path}' }}, {more} }})");
        let text = format!(
            "local ui = require('zeno.ui')
             return {{ content = 'rows', draw = function() return {{ {line} }} end }}"
        );
        let typed = Typed::new(&text);
        typed.fault().unwrap_or_else(|| typed.rows()[0].clone())
    };
    assert_eq!(drawn("cut = 'start'"), format!("…{}", &path[path.len() - 79..]));
    let right = drawn("cut = 'start', right = { { '9 files' } }");
    assert_eq!(right, format!("…{} 9 files", &path[path.len() - 71..]));
    assert_eq!(
        drawn("left = { { 'in ' } }, cut = 'start'"),
        format!("in …{}", &path[path.len() - 76..])
    );
    assert!(drawn("cut = 'middle'").contains("`cut` is"), "{}", drawn("cut = 'middle'"));
}

#[test]
fn files_are_not_lost_in_silence_once_drop_is_off() {
    let fails = "drop = function() error('boom', 0) end,";
    let rows = Typed::new(&picker(fails, ""));
    let on_rows = || {
        let dropped = on_row(&rows.shown().frame, 1).expect("the item is there");
        rows.input(RowsInput::Drop(dropped))
    };
    let shell = Typed::new(&format!("return {{ content = 'shell', {fails} }}"));
    let on_shell = || {
        shell.code.tell(Told::Drop { files: files(&["/one"]), place: Place::default() });
        shell.shown().notice.take()
    };
    for drop_files in [&on_rows as &dyn Fn() -> Option<String>, &on_shell] {
        assert_eq!(drop_files().as_deref(), Some("boom"));
        let said: Vec<_> = (0..6).map(|_| drop_files().unwrap_or_default()).collect();
        assert!(said[5].contains("`drop` is off since it kept failing"), "{said:?}");
    }
}
