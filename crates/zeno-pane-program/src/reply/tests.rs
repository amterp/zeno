use zeno_core::file_ref::FileRef;
use zeno_core::plugin_prompt::PluginReply;
use zeno_lua::host::FileStat;
use zeno_lua::prompt::Asking;
use zeno_rows::{At, Item, Key, Made, Row};

use super::*;
use crate::schema::Schema;

/// The answer as the program reads it, but for what every answer has.
fn read(reply: &Reply) -> Json {
    let mut answer = reply.written(7, 3);
    assert!(Schema::of("ToProgram").allows(&answer), "{answer}");
    let parts = answer.as_object_mut().unwrap();
    for (name, value) in [("type", json!("answer")), ("seq", json!(7)), ("id", json!(3))] {
        assert_eq!(parts.remove(name), Some(value));
    }
    answer
}

fn ran() -> ExecResult {
    ExecResult { exit_code: Some(0), duration_ms: 12, ..ExecResult::default() }
}

#[test]
fn a_command_that_failed_has_its_output_and_no_reason() {
    let done = read(&Reply::of_exec(ExecResult { stdout: b"fig\n".to_vec(), ..ran() }));
    assert_eq!(
        done,
        json!({ "ok": true, "result": {
            "exit_code": 0, "stdout": "fig\n", "stderr": "", "stdout_truncated": false,
            "stderr_truncated": false, "timed_out": false, "duration_ms": 12,
        } })
    );

    let failed = ExecResult { exit_code: Some(3), stderr: vec![0xff, b'a'], ..ran() };
    let failed = read(&Reply::of_exec(failed));
    assert_eq!((&failed["ok"], failed.get("reason")), (&json!(false), None));
    assert_eq!(failed["result"]["exit_code"], 3);
    assert_eq!(failed["result"]["stderr_base64"], "/2E=");
    assert!(failed["error"].as_str().is_some_and(|error| !error.is_empty()), "{failed}");

    let failure = Some(IoFailure::new("unreachable"));
    let never = read(&Reply::of_exec(ExecResult { failure, ..ExecResult::default() }));
    assert_eq!((&never["reason"], never.get("result")), (&json!("unreachable"), None));
}

#[test]
fn a_spawned_command_ends_with_its_code_or_what_ended_it() {
    let exit = |exit| read(&Reply::of_exit(exit));
    let usual = SpawnExit::default();
    assert_eq!(
        exit(SpawnExit { exit_code: Some(0), ..usual.clone() }),
        json!({ "ok": true, "result": { "exit_code": 0 } })
    );
    assert_eq!(
        exit(SpawnExit { signal: Some(9), ..usual.clone() }),
        json!({ "ok": false, "result": { "signal": 9 }, "error": "signal 9 ended it" })
    );
    let lost = exit(SpawnExit { reason: Some("unreachable"), ..usual });
    assert_eq!((&lost["ok"], &lost["reason"]), (&json!(false), &json!("unreachable")));
}

#[test]
fn a_file_answers_with_its_content_or_its_facts() {
    let file = |answer| read(&Reply::of_file(Ok(answer)))["result"].take();
    assert_eq!(file(FileAnswer::Read(b"fig".to_vec())), json!({ "bytes": 3, "content": "fig" }));
    assert_eq!(
        file(FileAnswer::Read(vec![0xff, 0])),
        json!({ "bytes": 2, "content_base64": "/wA=" })
    );
    assert_eq!(file(FileAnswer::Written(4)), json!({ "bytes": 4 }));
    assert_eq!(file(FileAnswer::Stat(None)), json!({ "exists": false }));
    let stat = FileStat { kind: "file", size_bytes: 4, modified_at_ms: Some(5) };
    assert_eq!(
        file(FileAnswer::Stat(Some(stat))),
        json!({ "exists": true, "kind": "file", "size_bytes": 4, "modified_at_ms": 5 })
    );
    let gone = read(&Reply::of_file(Err(IoFailure::new("not_found"))));
    assert_eq!(
        gone,
        json!({
            "ok": false, "reason": "not_found", "error": "No such file or directory.",
        })
    );
}

#[test]
fn a_copy_that_failed_names_the_files_that_arrived() {
    let fig = FileRef { daemon: "d1".into(), path: "/srv/fig".into(), ..FileRef::default() };
    let named = json!({ "files": [{ "daemon": "d1", "machine": "", "path": "/srv/fig" }] });
    let done = read(&Reply::of_copy(FilesCopied { files: vec![fig.clone()], failure: None }));
    assert_eq!(done, json!({ "ok": true, "result": named }));
    let failure = Some(IoFailure { reason: "io_error", error: Some("the disk is full".into()) });
    let failed = read(&Reply::of_copy(FilesCopied { files: vec![fig], failure }));
    assert_eq!(
        failed,
        json!({
            "ok": false, "result": named, "reason": "io_error", "error": "the disk is full",
        })
    );
}

#[test]
fn a_page_has_its_items_and_where_the_wanted_one_is() {
    let item = Made { key: Key::Number(4), row: Row::default(), text: None, value: None };
    let page = Page {
        total: 9,
        matching: 5,
        from: 2,
        items: vec![Item::Made(item.into())],
        at: Some(At { index: 2, exact: true }),
    };
    let result = read(&Reply::of_page(Ok(page)))["result"].take();
    assert_eq!(
        (&result["total"], &result["matching"], &result["from"]),
        (&9.into(), &5.into(), &2.into())
    );
    assert_eq!(result["at"], json!({ "index": 2, "exact": true }));
    assert_eq!(result["items"][0]["key"], 4);
    let failed = read(&Reply::of_page(Err("it is gone".into())));
    assert_eq!(failed, json!({ "ok": false, "reason": "failed", "error": "it is gone" }));
}

#[test]
fn an_answer_of_the_person_that_was_not_offered_is_none() {
    let asks = |asking, opts| Asks::read(asking, &opts).unwrap();
    let pick = asks(Asking::Pick, json!({ "options": ["fig", "pear"] }));
    let many = asks(Asking::Pick, json!({ "options": ["fig", "pear"], "multiple": true }));
    let input = asks(Asking::Input, json!({}));
    let confirm = asks(Asking::Confirm, json!({ "title": "Eat?", "type_to_confirm": "fig" }));
    let typed = |text: &str| PaneAnswer::Given(PluginReply::Text(text.into()));
    let agreed = |typed: &str| PaneAnswer::Given(PluginReply::Confirmed { typed: typed.into() });
    for (asks, answer, result) in [
        (&pick, typed("fig"), json!({ "picked": "fig" })),
        (&pick, typed("plum"), json!({ "picked": null })),
        (
            &many,
            PaneAnswer::Given(PluginReply::Picked(vec!["pear".into()])),
            json!({ "picked": ["pear"] }),
        ),
        (&input, typed("plum"), json!({ "text": "plum" })),
        (&input, PaneAnswer::Nothing, json!({ "text": null })),
        (&confirm, agreed("fig"), json!({ "confirmed": true })),
        (&confirm, agreed("pear"), json!({ "confirmed": false })),
        (&confirm, PaneAnswer::Nothing, json!({ "confirmed": false })),
    ] {
        let answer = read(&Reply::of_person(asks, answer));
        assert_eq!(answer, json!({ "ok": true, "result": result }));
    }
    let nobody = read(&Reply::of_person(&input, PaneAnswer::NoWindow));
    assert_eq!(nobody["reason"], "no_window");
}

#[test]
fn a_call_that_may_have_happened_says_so() {
    let ending = |ending| read(&Reply::of_ending(ending));
    let returned = Detail::Returned { result: json!([1]), revision: "a.1".into() };
    let done = ending(Ending::done().with(returned));
    assert_eq!(done, json!({ "ok": true, "result": { "result": [1] } }));
    let made = Detail::Made { pane: "p1".into(), callsign: "otter".into() };
    let made = ending(Ending::done().with(made));
    assert_eq!(made["result"], json!({ "pane": "p1", "callsign": "otter" }));

    let why = Detail::Explanation { message: "the fig is eaten".into() };
    let refused = ending(Ending::refused(Reason::Failed).with(why));
    assert_eq!(refused, json!({ "ok": false, "reason": "failed", "error": "the fig is eaten" }));
    assert_eq!(ending(Ending::refused(Reason::NoPane))["reason"], "no_pane");
    assert_eq!(ending(Ending::gave_up(Reason::Unreachable))["reason"], "unreachable");
    assert_eq!(ending(Ending::unknown(Reason::NoAnswer))["reason"], "unknown");
}
