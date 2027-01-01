//! The model the pane types were designed on (`docs/pane-types-model`) against what was built: one
//! of its types runs here as it is, and each of its checks has a test or a reason to wait.

use std::collections::BTreeSet;

use serde_json::json;
use zeno_lua::host::JsonMap;
use zeno_lua::pane_code::{Behavior, Call, CallEnd, Told};
use zeno_lua::testing::run_files;

use crate::bench::Bench;
use crate::pane_code::{Typed, object, source};
use crate::pane_rows::write_empty;

const MODEL: &str = include_str!("../../../../docs/pane-types-model/run.lua");
const BOOKMARKS: &str = include_str!("../../../../docs/pane-types-model/panes/bookmarks.lua");

const BROWSER: &str = include_str!("../../../../docs/pane-types-model/panes/browser.lua");

const TESTS: [&str; 8] = [
    include_str!("pane_code.rs"),
    include_str!("pane_jobs.rs"),
    include_str!("pane_model.rs"),
    include_str!("pane_rows.rs"),
    include_str!("pane_types.rs"),
    include_str!("../../../zeno-daemon/src/pane_types.rs"),
    include_str!("../../../zeno-daemon/tests/daemon/lua_types.rs"),
    include_str!("../../../zeno-daemon/tests/daemon/pane_types.rs"),
];

/// The model's checks that a test here makes, by the test.
const MADE: &[(&str, &[&str])] = &[
    (
        "a_load_waits_while_the_pane_s_other_handlers_run",
        &["a key while git runs", "a task that fails keeps what was typed while it waited"],
    ),
    (
        "a_new_load_replaces_the_one_of_its_name_and_a_task_waits_its_turn",
        &[
            "older loads were dropped",
            "the last file wins",
            "nothing announced before git has staged",
            "staged",
            "two files staged quickly are both staged",
            "both comments are posted, in order",
            "a canceled load changes nothing",
        ],
    ),
    (
        "a_task_that_fails_undoes_one_stretch_and_the_next_task_begins",
        &["git's error reaches the pane"],
    ),
    (
        "what_waits_is_refused_outside_a_load_a_task_or_a_method",
        &["waiting outside a task is refused"],
    ),
    (
        "a_method_answers_with_what_it_returns_and_knows_its_caller",
        &["a call has no answer while it waits", "then it is done"],
    ),
    (
        "a_method_that_fails_says_whether_anything_may_have_happened",
        &[
            "`fail` after a wait is still a refusal",
            "a call whose command may have run is not a refusal",
        ],
    ),
    (
        "open_has_the_arguments_and_the_saved_fields",
        &["a restart brings back the fields, not the arguments"],
    ),
    ("a_type_whose_open_fails_stops_and_says_why", &["no file or command"]),
    (
        "changed_runs_for_each_field_that_moved_until_none_does",
        &["line starts over for another file"],
    ),
    (
        "fields_that_chase_each_other_fail_and_are_named",
        &["fields that chase each other fail", "and say which"],
    ),
    ("what_a_type_does_not_declare_is_refused", &["a nested write is refused"]),
    (
        "a_handler_that_fails_changes_nothing_and_sends_nothing",
        &["a failed handler changes nothing"],
    ),
    (
        "the_model_s_shell_type_runs_as_it_is",
        &["the declared key ran the type's code", "a method answers from a shell"],
    ),
    (
        "a_shell_runs_the_lua_of_its_type_and_outlives_its_mistakes",
        &[
            "only undeclared keys reach the program",
            "new code keeps the program and the fields",
            "a key whose code fails never reaches the program",
            "and the type works again once it fits",
        ],
    ),
    ("a_type_that_only_picks_its_content_runs_no_code", &["a type may be its content alone"]),
    (
        "a_load_works_on_the_files_of_another_machine_as_on_its_own",
        &["git runs where the repository is"],
    ),
    ("a_load_that_reaches_no_machine_says_so", &["so does a command"]),
    ("an_item_is_found_by_its_key", &["an item can be read by its key"]),
    (
        "a_pane_draws_once_for_all_that_its_lists_have_new",
        &["the diff on screen is drawn once for a key"],
    ),
    ("a_handler_that_fails_leaves_its_lists_and_rows_as_they_were", &["and a change to a list"]),
    ("a_key_after_a_move_waits_until_the_list_has_loaded", &["and the move is made once it has"]),
    (
        "a_draw_that_fails_undoes_scratch_and_fields",
        &["a failed draw undoes `scratch` with the fields"],
    ),
    (
        "lists_that_fill_lists_have_settled_after_each_handler",
        &["every list has settled when the pane opens", "and after a key"],
    ),
    (
        "the_model_s_browser_works_before_its_list_has_loaded",
        &["keys before the list has loaded", "reveal keeps its file while the list loads"],
    ),
];

/// The checks whose rules the daemon keeps, for a type in any language, by the test.
const OF_ANY_CODE: &[(&str, &[&str])] = &[
    (
        "what_a_type_cannot_be_made_with_is_refused_and_makes_nothing",
        &["a missing argument makes no pane", "nor does an unknown one"],
    ),
    (
        "code_runs_only_for_the_source_and_content_the_pane_was_made_with",
        &["code for another content is not run"],
    ),
    (
        "a_shell_whose_type_is_gone_gives_its_keys_back_and_says_why",
        &["with its plugin off it is a plain shell"],
    ),
];

/// The model's checks that wait for a page.
const WAIT: &[&str] = &[
    "a document until there is an address",
    "then the address, in the same pane",
    "and on the machine that serves it",
    "new code leaves the page up",
];

/// The model's types, and for each that draws rows the plugin tests in `tests/model` that make its
/// checks, by the names they have there.
const PANES: [(&str, &str); 6] = [
    ("panes/bookmarks.lua", BOOKMARKS),
    ("panes/browser.lua", BROWSER),
    ("panes/diff.lua", include_str!("../../../../docs/pane-types-model/panes/diff.lua")),
    ("panes/log.lua", include_str!("../../../../docs/pane-types-model/panes/log.lua")),
    ("panes/queue.lua", include_str!("../../../../docs/pane-types-model/panes/queue.lua")),
    ("panes/viewer.lua", include_str!("../../../../docs/pane-types-model/panes/viewer.lua")),
];
const CASES: [(&str, &str); 4] = [
    ("browser.lua", include_str!("../model/browser.lua")),
    ("diff.lua", include_str!("../model/diff.lua")),
    ("log.lua", include_str!("../model/log.lua")),
    ("queue.lua", include_str!("../model/queue.lua")),
];

/// The names of the checks that a file makes.
fn checks_of(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| {
        let (_, rest) = line.split_once("check(\"")?;
        Some(rest.split_once("\", ").expect(line).0)
    })
}

#[test]
fn every_check_of_the_model_is_made_here_or_has_a_reason_to_wait() {
    let mut names = BTreeSet::new();
    for name in checks_of(MODEL) {
        assert!(names.insert(name), "{name:?} is there twice");
    }
    let mut placed = BTreeSet::new();
    for (test, checks) in MADE.iter().chain(OF_ANY_CODE) {
        let is_there = TESTS.iter().any(|tests| tests.contains(&format!("fn {test}()")));
        assert!(is_there, "there is no test {test}");
        placed.extend(checks.iter().map(|check| assert_new(&names, check)));
    }
    let in_lua = CASES.iter().flat_map(|(_, text)| checks_of(text));
    placed.extend(in_lua.chain(WAIT.iter().copied()).map(|check| assert_new(&names, check)));
    let left: Vec<_> = names.difference(&placed).collect();
    assert!(left.is_empty(), "neither made nor waiting: {left:#?}");
}

fn assert_new<'a>(names: &BTreeSet<&'a str>, check: &'a str) -> &'a str {
    assert!(names.contains(check), "the model has no check {check:?}");
    check
}

#[test]
fn the_model_s_shell_type_runs_as_it_is() {
    let typed = Typed::new(BOOKMARKS);
    assert_eq!(typed.key("cmd+j"), None);
    let fields = typed.fields();
    let [bookmark] = fields["bookmarks"].as_array().unwrap().as_slice() else { panic!("{fields}") };
    assert!(bookmark["path"].as_str().unwrap().starts_with('/'), "{bookmark}");
    assert_eq!(typed.shown().events, [("bookmarked".to_string(), json!({ "file": bookmark }))]);
    let call = Call {
        method: "bookmarks".to_string(),
        args: JsonMap::new(),
        caller: None,
        through: Vec::new(),
    };
    typed.code.tell(Told::Call { id: 1, call });
    let answers = std::mem::take(&mut typed.shown().answers);
    let [answer] = answers.as_slice() else { panic!("{answers:?}") };
    assert_eq!(answer.end, CallEnd::Done(json!([bookmark])));
}

#[test]
fn the_model_s_types_that_draw_rows_run_as_they_are() {
    let files: Vec<_> = [("init.lua", "")].into_iter().chain(PANES).collect();
    let report = run_files(&source(&files), &CASES, "docs/pane-types-model".to_string());
    assert!(report.passed(), "\n{}", report.render());
}

#[test]
fn the_model_s_browser_works_before_its_list_has_loaded() {
    let bench = Bench::new();
    for path in ["~/repo/one.txt", "~/repo/two.txt", "~/repo/sub/deep.txt"] {
        write_empty(&bench.host, path);
    }
    let host = bench.host.clone();
    host.hold_list_answers(true);
    let file = |path: &str, kind: &str| {
        let path = format!("{}/{path}", host.recorded().world.machine.home);
        json!({ "daemon": "local", "machine": "", "path": path, "kind": kind })
    };
    let args = json!({ "root": file("repo", "directory") });
    let typed = Typed::in_bench(bench, BROWSER, args, json!({}));
    let selected = || typed.fields()["selected"]["path"].as_str().unwrap_or_default().to_string();
    assert_eq!(typed.press("j"), None);
    assert_eq!(selected(), "");
    host.hold_list_answers(false);
    assert!(selected().ends_with("/repo/one.txt"), "{}", selected());

    host.hold_list_answers(true);
    let args = object(json!({ "file": file("repo/sub/deep.txt", "file") }));
    let call = Call { method: "reveal".to_string(), args, caller: None, through: Vec::new() };
    typed.code.tell(Told::Call { id: 1, call });
    assert!(selected().ends_with("/sub/deep.txt"), "{}", selected());
    host.hold_list_answers(false);
    assert!(selected().ends_with("/sub/deep.txt"), "{}", selected());
}

#[test]
fn lists_that_fill_lists_have_settled_after_each_handler() {
    let typed = Typed::new(
        "local ui = require('zeno.ui')
         return { content = 'rows',
           fields = {
             group = { type = 'string', optional = true }, pr = { type = 'int', optional = true },
             text = { type = 'string', default = 'none' },
           },
           open = function(view)
             view.scratch.groups = zeno.list({ key = 'name' })
             view.scratch.prs = zeno.list({ key = 'number' })
             view.scratch.groups:set({ { name = 'mine' }, { name = 'theirs' } })
           end,
           changed = {
             group = function(view)
               local mine = view.fields.group == 'mine'
               view.scratch.prs:set(mine and { { number = 1 } } or { { number = 2 }, { number = 3 } })
             end,
             pr = function(view) view.fields.text = 'detail ' .. view.fields.pr end,
           },
           draw = function(view) return {
             ui.list({ id = 'groups', source = view.scratch.groups, selected = 'group', height = 2,
               row = function(group) return { { group.name } } end }),
             ui.list({ id = 'prs', source = view.scratch.prs, selected = 'pr', height = 2,
               row = function(pr) return { { '#' .. pr.number } } end }),
             ui.line({ { view.fields.text } }),
           } end }",
    );
    assert_eq!(typed.rows(), [">mine", "theirs", ">#1", "", "detail 1"]);
    assert_eq!(typed.press("j"), None);
    assert_eq!(typed.rows(), ["mine", ">theirs", ">#2", "#3", "detail 2"]);
}

#[test]
fn a_draw_that_fails_undoes_scratch_and_fields() {
    let typed = Typed::new(
        "local ui = require('zeno.ui')
         return { content = 'rows',
           fields = { file = { type = 'string', default = 'one' } },
           open = function(view) view.scratch.shows = 'one' end,
           keys = {
             t = function(view) view.fields.file, view.scratch.shows = 'two', 'two' end,
             x = function() end,
           },
           draw = function(view)
             if view.fields.file == 'two' then error('boom', 0) end
             return { ui.line({ { view.fields.file .. ' ' .. view.scratch.shows } }) }
           end }",
    );
    assert_eq!(typed.press("t").as_deref(), Some("boom"));
    assert_eq!(typed.press("x"), None);
    assert_eq!(
        (typed.rows(), typed.fields()["file"].clone()),
        (vec!["one one".to_string()], json!("one"))
    );
}
