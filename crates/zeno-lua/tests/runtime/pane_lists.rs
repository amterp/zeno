//! The lists of files that a pane type opens (`docs/pane-types.md`, section 5.3).

use crate::bench::Bench;
use crate::pane_code::{Typed, source};

/// A type whose key `cmd+j` adds 1 to `at` and does `does`, with a `title` that does `title`.
fn listing(does: &str, title: &str) -> Typed {
    Typed::new(&format!(
        "return {{ content = 'shell',
           fields = {{ at = {{ type = 'int', default = 0 }} }},
           title = function(view) if view.fields.at > 0 then {title} end return 't' end,
           keys = {{ ['cmd+j'] = function(view)
             view.fields.at = view.fields.at + 1
             {does}
           end }} }}",
    ))
}

#[test]
fn a_pane_opens_the_lists_of_a_directory_and_of_a_file_on_any_machine() {
    let typed = listing(
        "local here = zeno.fs.file('~/work')
         local there = { daemon = 'far', path = '/logs/a.log' }
         for _, list in ipairs({
           zeno.fs.open_list('~/work'), zeno.fs.open_list(here), zeno.fs.open_lines(there),
           zeno.fs.open_lines('/a.log', { follow = true }),
         }) do
           assert(type(list) == 'userdata')
         end",
        "",
    );
    assert_eq!(typed.key("cmd+j"), None);
    assert_eq!(typed.fields()["at"], 1);
}

#[test]
fn a_list_is_opened_by_what_may_change_the_pane_and_by_nothing_else() {
    let typed = listing("", "zeno.fs.open_list('/')");
    let said = typed.key("cmd+j").expect("`title` opens no list");
    assert!(said.contains("zeno.fs.open_list: `title` only says what to call the pane"), "{said}");

    let mut bench = Bench::new();
    bench.load(&[source(&[("init.lua", "print(select(2, pcall(zeno.fs.open_lines, '/a')))")])]);
    let said = bench.printed().join("\n");
    assert!(said.contains("zeno.fs.open_lines: only a pane shows a list"), "{said}");
}

#[test]
fn a_file_that_cannot_be_one_is_refused() {
    for wrong in ["'notes'", "3", "{ path = 4 }", "nil"] {
        let typed = listing(&format!("zeno.fs.open_list({wrong})"), "");
        let said = typed.key("cmd+j").unwrap_or_else(|| panic!("`{wrong}` is refused"));
        assert!(said.contains("zeno.fs"), "`{wrong}`: {said}");
        assert_eq!(typed.fields()["at"], 0);
    }
}

#[test]
fn a_wrong_option_is_refused() {
    for (options, saying) in [
        ("{ follow = 1 }", "follow must be a boolean"),
        ("{ tail = true }", "unknown open_lines option tail"),
    ] {
        let typed = listing(&format!("zeno.fs.open_lines('/a.log', {options})"), "");
        let said = typed.key("cmd+j").unwrap_or_else(|| panic!("`{options}` is refused"));
        assert!(said.contains(saying), "`{options}`: {said}");
    }
}

#[test]
fn a_pane_keeps_sixteen_lists_and_those_it_let_go_of_do_not_count() {
    let dropping = listing("for _ = 1, 100 do zeno.fs.open_list('/') end", "");
    assert_eq!(dropping.key("cmd+j"), None);

    let keeping = listing(
        "view.scratch.lists = view.scratch.lists or {}
         for _ = 1, 8 do table.insert(view.scratch.lists, zeno.fs.open_list('/')) end",
        "",
    );
    assert_eq!(keeping.key("cmd+j"), None);
    assert_eq!(keeping.key("cmd+j"), None);
    let said = keeping.key("cmd+j").expect("a list too many");
    assert!(said.contains("the pane has 16 lists open already"), "{said}");
}
