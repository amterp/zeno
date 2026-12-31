//! The model the pane types were designed on (`docs/pane-types-model`) against what was built: one
//! of its types runs here as it is, and each of its checks has a test or a reason to wait.

use std::collections::BTreeSet;

use serde_json::json;
use zeno_lua::host::JsonMap;
use zeno_lua::pane_code::{Behavior, Call, CallEnd, Told};

use crate::pane_code::Typed;

const MODEL: &str = include_str!("../../../../docs/pane-types-model/run.lua");
const BOOKMARKS: &str = include_str!("../../../../docs/pane-types-model/panes/bookmarks.lua");

const TESTS: [&str; 7] = [
    include_str!("pane_code.rs"),
    include_str!("pane_jobs.rs"),
    include_str!("pane_model.rs"),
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

/// The model's checks that wait for more kinds of content, by what they need.
const WAIT: &[(&str, &[&str])] = &[
    (
        "a list, which finds and moves what is selected",
        &[
            "keys before the list has loaded",
            "last entry is selected",
            "two quick Enters open one viewer",
            "viewer opened",
            "a directory leaves the viewer alone",
            "viewer follows the selection",
            "a filter that hides the selected item moves it",
            "reveal keeps its file while the list loads",
            "and after it",
            "h goes up, on the directory it left",
            "a directory given without its kind is gone into",
            "the viewer shows a revealed file given without its kind",
            "a file that is not there is not revealed",
            "h at the top stays there",
            "first file selected, its diff loaded",
            "the list moved on",
            "follows the end",
            "stays put after moving up",
            "G follows again",
            "go_to",
            "a filter moves to a line that is shown",
            "a failed refresh keeps the list and says why",
            "an item can be read by its key",
            "every list has settled when the pane opens",
            "and after a key",
            "a browser lists the other machine's files",
            "and what it selects names that machine",
            "so does the directory above",
            "a list says which machine is away",
            "and the list loads when it is back",
            "and a change to a list",
        ],
    ),
    (
        "rows, which `draw` makes and which say what has the keys",
        &[
            "tab moves the keys to the lines",
            "the diff on screen is drawn once for a key",
            "a failed draw undoes `scratch` with the fields",
            "the input has the keys",
            "letters bound in `keys` type",
            "Tab leaves the input, and the comment keeps its pull request",
            "Return submits and gives the keys back",
            "Esc cancels",
        ],
    ),
    (
        "a page",
        &[
            "a document until there is an address",
            "then the address, in the same pane",
            "and on the machine that serves it",
            "new code leaves the page up",
        ],
    ),
    ("the verb that calls a method, which checks its arguments", &["a wrong argument is refused"]),
];

#[test]
fn every_check_of_the_model_is_made_here_or_has_a_reason_to_wait() {
    let mut names = BTreeSet::new();
    for line in MODEL.lines() {
        let Some((_, rest)) = line.split_once("check(\"") else { continue };
        let (name, _) = rest.split_once("\", ").expect(line);
        assert!(names.insert(name), "{name:?} is there twice");
    }
    let mut placed = BTreeSet::new();
    for (test, checks) in MADE.iter().chain(OF_ANY_CODE) {
        let is_there = TESTS.iter().any(|tests| tests.contains(&format!("fn {test}()")));
        assert!(is_there, "there is no test {test}");
        placed.extend(checks.iter().map(|check| assert_new(&names, check)));
    }
    placed.extend(WAIT.iter().flat_map(|(_, checks)| *checks).map(|c| assert_new(&names, c)));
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
