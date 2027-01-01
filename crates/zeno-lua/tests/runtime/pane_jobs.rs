//! A pane type's loads, tasks and methods, which may wait (`docs/pane-types.md`, sections 4.3, 8
//! and 11.1).

use std::time::Duration;

use serde_json::json;
use zeno_lua::host::{ExecResult, Intent, IoFailure, Json};
use zeno_lua::pane_code::{Behavior, Call, CallEnd, Told};
use zeno_lua::testing::FixturePane as Pane;
use zeno_verbs::{Ending, Reason};

use crate::bench::Bench;
use crate::pane_code::{Typed, object, source};

/// A type with a field `log`, to which `note(view, text)` adds, and the given functions.
fn typed(rest: &str) -> Typed {
    let bench = Bench::new();
    // Each program runs until a test ends it.
    for _ in 0..20 {
        bench.host.expect_exec(Duration::from_hours(1), ExecResult::default());
    }
    let text = format!(
        "local function note(view, text) view.fields.log = view.fields.log .. text .. ';' end
         local function run(name) return zeno.exec({{ name }}) end
         return {{ content = 'shell', fields = {{
             log = {{ type = 'string', default = '' }},
             command = {{ type = 'list', of = 'string', optional = true }},
             marked = {{ type = 'list', of = 'file', optional = true }},
           }},
           {rest} }}",
    );
    Typed::in_bench(bench, &text, json!({}), json!({}))
}

fn said(text: &str) -> ExecResult {
    ExecResult { exit_code: Some(0), stdout: text.as_bytes().to_vec(), ..ExecResult::default() }
}

fn failed(reason: &'static str) -> ExecResult {
    ExecResult { failure: Some(IoFailure::new(reason)), ..ExecResult::default() }
}

impl Typed {
    fn log(&self) -> String {
        self.fields()["log"].as_str().unwrap_or_default().to_string()
    }

    fn programs(&self) -> Vec<String> {
        let asked = self.bench.host.exec_requests();
        asked.into_iter().map(|(_, exec)| exec.argv.join(" ")).collect()
    }

    /// Lets the program that was asked for as number `at` end as `result` says.
    fn end_program(&mut self, at: usize, result: &ExecResult) {
        let (id, _) = self.bench.host.exec_requests()[at].clone();
        self.bench.runtime.exec_finished(id, result);
    }

    fn call(&self, id: u64, method: &str, args: Json) {
        self.call_through(id, method, args, &[]);
    }

    fn call_through(&self, id: u64, method: &str, args: Json, through: &[&str]) {
        let call = Call {
            method: method.to_string(),
            args: object(args),
            caller: Some("p1caller".to_string()),
            through: through.iter().map(ToString::to_string).collect(),
        };
        self.code.tell(Told::Call { id, call });
    }

    fn ends(&self) -> Vec<(u64, CallEnd)> {
        let answers = std::mem::take(&mut self.shown().answers);
        answers.into_iter().map(|answer| (answer.id, answer.end)).collect()
    }
}

#[test]
fn a_load_waits_while_the_pane_s_other_handlers_run() {
    let mut typed = typed(
        "keys = {
           ['cmd+j'] = function(view)
             view:load('it', function()
               note(view, 'began')
               local ran = run('git')
               note(view, ran.stdout)
             end)
             note(view, 'key')
           end,
           ['cmd+k'] = function(view) note(view, 'other') end,
         }",
    );
    typed.key("cmd+j");
    assert_eq!(typed.log(), "key;began;", "a key does not wait for the load it begins");
    typed.key("cmd+k");
    typed.end_program(0, &said("done"));
    assert_eq!(typed.log(), "key;began;other;done;");
}

#[test]
fn a_new_load_replaces_the_one_of_its_name_and_a_task_waits_its_turn() {
    let mut typed = typed(
        "keys = {
           ['cmd+j'] = function(view)
             view.scratch.n = (view.scratch.n or 0) + 1
             local name = 'load' .. view.scratch.n
             view:load('it', function() note(view, run(name).stdout) end)
           end,
           ['cmd+k'] = function(view)
             view.scratch.n = (view.scratch.n or 0) + 1
             local name = 'task' .. view.scratch.n
             view:task('one by one', function() note(view, run(name).stdout) end)
           end,
           ['cmd+l'] = function(view) view:cancel('one by one') end,
         }",
    );
    typed.key("cmd+j");
    typed.key("cmd+j");
    assert_eq!(typed.programs(), ["load1", "load2"]);
    typed.end_program(0, &said("one"));
    typed.end_program(1, &said("two"));
    assert_eq!(typed.log(), "two;", "the first load was dropped where it waited");

    typed.key("cmd+k");
    typed.key("cmd+k");
    typed.key("cmd+k");
    assert_eq!(typed.programs().len(), 3, "one task of a name runs at a time");
    typed.end_program(2, &said("three"));
    assert_eq!(typed.programs()[3], "task4");
    typed.key("cmd+l");
    typed.end_program(3, &said("four"));
    assert_eq!(typed.programs().len(), 4, "the task behind it is canceled too");
    assert_eq!(typed.log(), "two;three;");
}

#[test]
fn a_task_that_fails_undoes_one_stretch_and_the_next_task_begins() {
    let mut typed = typed(
        "keys = {
           ['cmd+j'] = function(view)
             view:task('t', function()
               note(view, 'one')
               run('git')
               note(view, 'two')
               error('boom', 0)
             end)
           end,
           ['cmd+k'] = function(view) view:task('t', function() note(view, 'next') end) end,
         }",
    );
    typed.key("cmd+j");
    typed.key("cmd+k");
    typed.end_program(0, &said(""));
    assert_eq!(typed.shown().notice.as_deref(), Some("boom"));
    assert_eq!(typed.log(), "one;next;");
}

#[test]
fn what_waits_is_refused_outside_a_load_a_task_or_a_method() {
    for (does, saying) in [
        ("run('git')", "call it in a load, a task or a method"),
        ("zeno.fs.read('/a')", "zeno.fs.read waits, so call it in a load, a task or a method"),
        ("zeno.fs.copy({ '/a' }, '/b')", "zeno.fs.copy waits"),
        ("zeno.canvas.read(view.pane)", "zeno.canvas.read waits"),
        ("zeno.pane(view.pane):close({ await = true })", "`await` works in a load, a task"),
        ("ui.confirm({ title = 'Sure?' })", "ui.confirm waits"),
    ] {
        let typed = typed(&format!("keys = {{ ['cmd+j'] = function(view) {does} end }}"));
        let said = typed.key("cmd+j").unwrap_or_else(|| panic!("`{does}` is refused"));
        assert!(said.contains(saying), "`{does}`: {said}");
        assert!(typed.programs().is_empty());
    }
}

/// What a daemon keeps of its own panes is there at once, and a pane on another machine has to be
/// asked about.
#[test]
fn a_pane_on_another_machine_is_read_only_where_a_pane_may_wait() {
    let mut typed = typed(
        "methods = { pane = { args = { id = 'string' }, run = function(view, args)
             view.scratch.pane = args.id
           end } },
         keys = {
           ['cmd+j'] = function(view) zeno.pane.describe(view.scratch.pane) note(view, 'described') end,
           ['cmd+k'] = function(view) zeno.pane.get(view.scratch.pane) note(view, 'got') end,
           ['cmd+l'] = function(view)
             local _, why = zeno.pane.items(view.scratch.pane)
             note(view, 'items ' .. why)
           end,
           ['cmd+m'] = function(view)
             view:task('read', function()
               note(view, #zeno.pane.describe(view.scratch.pane).fields .. ' fields')
               note(view, type(zeno.pane.get(view.scratch.pane).fields))
               local _, why = zeno.pane.items(view.scratch.pane)
               note(view, why)
             end)
           end,
         }",
    );
    typed.bench.pane("near");
    typed.bench.pane_like(Pane { callsign: "far".into(), owned: false, ..Pane::default() });

    typed.call(1, "pane", json!({ "id": "id-near" }));
    for chord in ["cmd+j", "cmd+k", "cmd+l"] {
        assert_eq!(typed.key(chord), None);
    }
    assert_eq!(typed.log(), "described;got;items invalid;");

    typed.call(2, "pane", json!({ "id": "id-far" }));
    for (chord, name) in [("cmd+j", "describe"), ("cmd+k", "get"), ("cmd+l", "items")] {
        let said = typed.key(chord).unwrap_or_else(|| panic!("`{name}` is refused"));
        let saying = format!("zeno.pane.{name} waits, so call it in a load, a task or a method");
        assert!(said.contains(&saying), "{said}");
    }
    typed.key("cmd+m");
    assert_eq!(typed.log(), "described;got;items invalid;0 fields;table;invalid;");
}

#[test]
fn a_handler_that_is_undone_begins_no_load_and_a_load_that_is_undone_starts_no_program() {
    let typed = typed(
        "changed = { log = function(view) if view.fields.log == 'x;' then error('no', 0) end end },
         keys = {
           ['cmd+j'] = function(view)
             view:load('it', function() run('git') end)
             error('boom', 0)
           end,
           ['cmd+k'] = function(view)
             view:load('it', function() note(view, 'x') run('git') end)
           end,
         }",
    );
    typed.key("cmd+j");
    typed.key("cmd+k");
    assert_eq!(typed.shown().notice.as_deref(), Some("no"));
    assert!(typed.programs().is_empty());
    assert_eq!(typed.log(), "");
}

#[test]
fn a_load_waits_for_files_one_at_a_time_and_for_a_verb() {
    let mut typed = typed(
        "keys = {
           ['cmd+j'] = function(view)
             view:load('files', function()
               local home = zeno.fs.file('~/notes/../a.txt')
               note(view, home.path)
               note(view, tostring(zeno.fs.write(home, 'text', { create_parents = true }).ok))
               note(view, zeno.fs.read(home).content)
               note(view, tostring(zeno.fs.stat(zeno.fs.parent(home)).exists))
               note(view, tostring(zeno.fs.parent(zeno.fs.file('/'))))
               note(view, zeno.fs.read(zeno.fs.file('/none')).reason)
             end)
           end,
           ['cmd+k'] = function(view)
             view:load('verb', function()
               local ok, ended = pcall(function()
                 return zeno.pane(view.pane):close({ operation = 'shut', await = true })
               end)
               note(view, ended.operation .. ' ' .. ended.outcome)
             end)
           end,
         }",
    );
    typed.key("cmd+j");
    let home = typed.bench.host.recorded().world.machine.home.clone();
    assert_eq!(typed.log(), format!("{home}/a.txt;true;text;true;nil;not_found;"));

    typed.key("cmd+k");
    assert_eq!(typed.bench.host.recorded().submissions.len(), 1);
    typed.bench.finish(1, Ending::refused(Reason::Cannot));
    let (log, notice) = (typed.log(), typed.shown().notice.clone());
    assert!(log.ends_with(";shut refused;"), "{log}, and said {notice:?}");
}

/// A pane refuses a call that a method of its own led to, so each call has to say which did.
#[test]
fn a_call_says_which_pane_makes_it_and_whose_methods_led_to_it() {
    let mut typed = typed(
        "methods = { pass = { run = function()
             zeno.pane.call_latest('id-other', 'show')
             zeno.pane.call('id-other', 'show')
           end } },
         keys = { ['cmd+j'] = function()
             zeno.pane.call_latest('id-other', 'show')
             zeno.pane.call('id-other', 'show')
           end }",
    );
    typed.bench.pane("other");
    typed.call_through(1, "pass", json!({}), &["p3first"]);
    typed.key("cmd+j");
    let own = typed.pane.id.clone();
    let recorded = typed.bench.host.recorded();
    let calls = recorded.submissions.iter().map(|sent| match &sent.intent {
        Intent::Call { caller, through, .. } => (caller.clone(), through.clone()),
        other => panic!("{other:?}"),
    });
    let from_method = (Some(own.clone()), vec!["p3first".to_string(), own.clone()]);
    let expected = [from_method, (Some(own), Vec::new())];
    assert_eq!(calls.collect::<Vec<_>>(), expected);
    let latest = recorded.latest_calls.iter();
    let latest = latest.map(|call| (call.caller.clone(), call.through.clone()));
    assert_eq!(latest.collect::<Vec<_>>(), expected);
}

/// A type whose key `cmd+j` puts files on two machines and copies, as `copies` says, and notes the
/// answer.
fn copying(copies: &str) -> Typed {
    typed(&format!(
        "keys = {{
           ['cmd+j'] = function(view)
             view:load('it', function()
               local far = {{ daemon = 'far', path = '/work' }}
               local function put(file) zeno.fs.write(file, 'text', {{ create_parents = true }}) end
               put('/a.txt') put('/folder/b') put('/folder/inner/c')
               put({{ daemon = 'far', path = '/work/a.txt' }})
               local copied = {copies}
               note(view, tostring(copied.ok) .. ' ' .. tostring(copied.error))
               for _, file in ipairs(copied.files) do note(view, file.daemon .. ' ' .. file.path) end
             end)
           end,
           ['cmd+k'] = function(view) view:cancel('it') end,
         }}",
    ))
}

#[test]
fn a_copy_says_where_each_file_is_now_and_numbers_a_name_that_is_taken() {
    let typed = copying("zeno.fs.copy({ '/a.txt', zeno.fs.file('/folder') }, far)");
    assert_eq!(typed.key("cmd+j"), None);
    assert_eq!(typed.log(), "true nil;far /work/a 2.txt;far /work/folder;");

    let typed = copying(
        "zeno.fs.copy({ { daemon = 'far', path = '/work' } }, '/folder')
         note(view, zeno.fs.read('/folder/work/a.txt').content)
         copied = zeno.fs.copy({ '/folder' }, '/folder/inner')
         note(view, zeno.fs.read('/folder/inner/folder/inner/c').content)
         note(view, tostring(zeno.fs.stat('/folder/inner/folder/inner/folder').exists))",
    );
    assert_eq!(typed.key("cmd+j"), None);
    let log = typed.log();
    assert!(log.starts_with("text;text;false;true nil;"), "{log}");
}

#[test]
fn a_copy_takes_the_files_that_a_field_holds() {
    let typed = copying(
        "(function()
           view.fields.marked = { zeno.fs.file('/a.txt'), zeno.fs.file('/folder') }
           return zeno.fs.copy(view.fields.marked, far)
         end)()",
    );
    assert_eq!(typed.key("cmd+j"), None);
    assert_eq!(typed.log(), "true nil;far /work/a 2.txt;far /work/folder;");
}

#[test]
fn a_copy_that_fails_says_why() {
    let typed = copying("zeno.fs.copy({ '/a.txt', '/none', '/folder' }, far)");
    assert_eq!(typed.key("cmd+j"), None);
    assert_eq!(typed.log(), "false /none does not exist;", "found before anything was copied");

    let typed = copying("zeno.fs.copy({ '/a.txt' }, '/folder/b')");
    assert_eq!(typed.key("cmd+j"), None);
    assert_eq!(typed.log(), "false there is no folder /folder/b;");
}

#[test]
fn a_copy_ends_with_the_load_that_waits_for_it() {
    let typed = copying("zeno.fs.copy({ '/a.txt' }, far)");
    typed.bench.host.hold_copies();
    typed.key("cmd+j");
    assert_eq!(typed.bench.host.copies_under_way(), 1);
    typed.key("cmd+j");
    assert_eq!(typed.bench.host.copies_under_way(), 1, "the new load's, and not the first one's");
    typed.key("cmd+k");
    assert_eq!(typed.bench.host.copies_under_way(), 0);
    assert_eq!(typed.log(), "");
}

/// A type whose key `cmd+j` looks at the file `/1`, then `/2` and so on, in place of the one before.
fn looking() -> Typed {
    let typed = typed(
        "keys = {
           ['cmd+j'] = function(view)
             view.scratch.n = (view.scratch.n or 0) + 1
             local path = '/' .. view.scratch.n
             view:load('it', function()
               note(view, path .. ' ' .. tostring(zeno.fs.stat(path).exists))
             end)
           end,
           ['cmd+k'] = function(view) view:cancel('it') end,
         }",
    );
    typed.bench.host.hold_file_calls();
    typed
}

/// Nothing ends a thread that waits for a disk, so a pane may not begin one for every key.
#[test]
fn a_canceled_file_call_keeps_the_pane_s_turn_until_the_disk_answers() {
    let typed = looking();
    for _ in 0..5 {
        typed.key("cmd+j");
    }
    let host = &typed.bench.host;
    assert_eq!(host.file_calls_under_way(), ["/1"]);
    host.answer_file_calls();
    assert_eq!(host.file_calls_under_way(), ["/5"], "only the newest load still waits");
    host.answer_file_calls();
    assert_eq!(typed.log(), "/5 false;");
}

#[test]
fn a_pane_says_which_file_it_has_waited_for_a_long_time() {
    let mut typed = looking();
    let says = |typed: &Typed| typed.shown().waits_for.clone();
    typed.key("cmd+j");
    typed.bench.advance(Duration::from_secs(4));
    assert_eq!(says(&typed), None);
    typed.bench.advance(Duration::from_secs(1));
    assert_eq!(says(&typed).as_deref(), Some("Still waiting to look at /1."));

    typed.key("cmd+k");
    assert_eq!(says(&typed), None, "nobody waits for it any more");
    typed.key("cmd+j");
    assert_eq!(says(&typed).as_deref(), Some("Still waiting to look at /1."), "it has the turn");
    typed.bench.host.answer_file_calls();
    assert_eq!(says(&typed), None, "the next has only begun");
    typed.bench.host.answer_file_calls();
    assert_eq!(typed.log(), "/2 false;");
}

#[test]
fn what_is_no_copy_is_refused() {
    for (copies, saying) in [
        ("zeno.fs.copy({}, far)", "pass a list with at least one file"),
        ("zeno.fs.copy('/a.txt', far)", "pass a list with at least one file"),
        ("zeno.fs.copy({ 'a.txt' }, far)", "zeno.fs"),
        ("zeno.fs.copy({ '/a.txt' })", "zeno.fs"),
    ] {
        let typed = copying(copies);
        typed.key("cmd+j");
        let notice = typed.shown().notice.clone().unwrap_or_default();
        assert!(notice.contains(saying), "`{copies}`: {notice:?}");
    }

    let mut bench = Bench::new();
    let code = "print(select(2, pcall(zeno.fs.copy, { '/a' }, '/b')))";
    bench.load(&[source(&[("init.lua", code)])]);
    let said = bench.printed().join("\n");
    assert!(said.contains("zeno.fs.copy: only a pane's type copies files"), "{said}");
}

#[test]
fn a_method_answers_with_what_it_returns_and_knows_its_caller() {
    let mut typed = typed(
        "methods = {
           add = { args = { text = 'string' }, run = function(view, args)
             note(view, args.text)
             return { log = view.fields.log, caller = view.caller }
           end },
           slow = { run = function(view) return run('git').stdout end },
           odd = { run = function() return print end },
         },
         keys = { ['cmd+j'] = function(view) note(view, tostring(view.caller)) end }",
    );
    typed.call(1, "add", json!({ "text": "x" }));
    assert_eq!(typed.ends(), [(1, CallEnd::Done(json!({ "log": "x;", "caller": "p1caller" })))]);
    typed.key("cmd+j");
    assert_eq!(typed.log(), "x;nil;");

    typed.call(2, "slow", json!({}));
    assert!(typed.ends().is_empty());
    typed.end_program(0, &said("late"));
    assert_eq!(typed.ends(), [(2, CallEnd::Done(json!("late")))]);

    typed.call(3, "odd", json!({}));
    let ends = typed.ends();
    assert!(
        matches!(&ends[..], [(3, CallEnd::Refused(why))] if why.contains("plain data")),
        "{ends:?}"
    );
}

#[test]
fn a_method_that_fails_says_whether_anything_may_have_happened() {
    for (does, result, outcome) in [
        ("view:fail('no')", None, "refused"),
        ("error('boom', 0)", None, "refused"),
        ("run('gh') error('boom', 0)", Some(said("")), "unknown"),
        ("run('gh') view:fail('no')", Some(said("")), "refused"),
        ("run('gh') view:fail('no')", Some(failed("unknown")), "unknown"),
        (
            "run('gh') view:fail('no')",
            Some(ExecResult { timed_out: true, ..ExecResult::default() }),
            "unknown",
        ),
        (
            "run('gh') view:fail('no', { nothing_happened = true })",
            Some(failed("unknown")),
            "refused",
        ),
        ("run('gh') view:fail('no')", Some(failed("unreachable")), "refused"),
    ] {
        let mut typed = typed(&format!(
            "methods = {{ it = {{ run = function(view) note(view, 'x') {does} end }} }}"
        ));
        typed.call(1, "it", json!({}));
        if let Some(result) = &result {
            typed.end_program(0, result);
        }
        let ends = typed.ends();
        let ended = match &ends[..] {
            [(1, CallEnd::Refused(_))] => "refused",
            [(1, CallEnd::Unknown(_))] => "unknown",
            _ => panic!("`{does}`: {ends:?}"),
        };
        assert_eq!(ended, outcome, "`{does}` after {result:?}");
        assert_eq!(typed.shown().notice, None, "its caller is told, and not the person");
    }
}

#[test]
fn a_canceled_method_ends_where_it_waits_and_one_that_has_not_begun_never_does() {
    let typed = typed("methods = { it = { run = function(view) run('git') note(view, 'x') end } }");
    typed.call(1, "it", json!({}));
    assert!(typed.bench.host.next_exec().is_some());
    typed.code.tell(Told::CancelCall { id: 1 });
    let ends = typed.ends();
    assert!(matches!(&ends[..], [(1, CallEnd::Unknown(_))]), "{ends:?}");
    assert_eq!(typed.bench.host.next_exec(), None, "its program is stopped");
    assert_eq!(typed.log(), "");
}

#[test]
fn eight_of_a_pane_s_jobs_wait_at_once() {
    let mut typed = typed(
        "keys = { ['cmd+j'] = function(view)
           for i = 1, 9 do view:load('n' .. i, function() note(view, run('p' .. i).stdout) end) end
         end }",
    );
    let refused = typed.key("cmd+j").expect("the ninth is refused");
    assert!(refused.contains("8 of this"), "{refused}");
    assert_eq!(typed.programs().len(), 8);
    typed.end_program(7, &said("eight"));
    assert_eq!(typed.log(), "eight;");
}

#[test]
fn what_a_job_waits_for_ends_with_the_pane_and_a_stopped_type_refuses_calls() {
    let mut typed = typed(
        "methods = { it = { run = function() run('git') end } },
         keys = { ['cmd+j'] = function() local held = {} while true do held[#held + 1] = {} end end }",
    );
    typed.call(1, "it", json!({}));
    assert!(typed.bench.host.next_exec().is_some());
    typed.code.tell(Told::Closing { restarts: false });
    typed.bench.advance(Duration::from_secs(1));
    assert_eq!(typed.bench.host.next_exec(), None, "its program is stopped");

    let failing = Typed::new(
        "return { content = 'shell', open = function() error('no', 0) end,
           methods = { it = { run = function() end } } }",
    );
    failing.call(2, "it", json!({}));
    assert_eq!(failing.ends(), [(2, CallEnd::Refused("no".to_string()))]);
}

#[test]
fn a_timer_may_begin_a_load() {
    let mut typed = typed(
        "open = function(view)
           zeno.after('1s', function()
             view:load('it', function() note(view, run('git').stdout) end)
           end)
         end",
    );
    typed.bench.advance(Duration::from_secs(2));
    typed.end_program(0, &said("done"));
    assert_eq!(typed.log(), "done;");
}

#[test]
fn a_pane_that_closes_as_a_handler_is_kept_ends_its_programs() {
    let mut typed = typed(
        "keys = {
           ['cmd+j'] = function(view) view:load('one', function() run('git') end) end,
           ['cmd+k'] = function(view) note(view, 'late') end,
         }",
    );
    typed.key("cmd+j");
    assert!(typed.bench.host.next_exec().is_some());
    typed.shown().gone = true;
    typed.key("cmd+k");
    typed.bench.advance(Duration::from_secs(1));
    assert_eq!(typed.bench.host.next_exec(), None, "its program is stopped");
}

#[test]
fn a_method_that_fails_after_starting_a_program_may_have_done_something() {
    for (starts, fails) in [
        ("zeno.exec({ 'git' }, { on_exit = function() end })", "error('boom', 0)"),
        ("zeno.spawn({ 'tail' })", "error('boom', 0)"),
        ("zeno.exec({ 'git' }, { on_exit = function() end })", "view:fail('boom')"),
    ] {
        let typed =
            typed(&format!("methods = {{ it = {{ run = function(view) {starts} {fails} end }} }}"));
        typed.bench.host.expect_spawn(Vec::new());
        typed.call(1, "it", json!({}));
        let ends = typed.ends();
        assert_eq!(ends, [(1, CallEnd::Unknown("boom".to_string()))], "{starts} {fails}");
    }
    let typed = typed("methods = { it = { run = function(view) error('boom', 0) end } }");
    typed.call(1, "it", json!({}));
    assert_eq!(typed.ends(), [(1, CallEnd::Refused("boom".to_string()))]);
}

#[test]
fn a_full_pane_may_still_replace_a_load() {
    let typed = typed(
        "keys = {
           ['cmd+j'] = function(view)
             for i = 1, 100 do view:task('all', function() run('git') end) end
           end,
           ['cmd+k'] = function(view) view:load('one', function() note(view, 'more') end) end,
           ['cmd+l'] = function(view)
             view:cancel('all')
             view:load('one', function() note(view, 'instead') end)
           end,
         }",
    );
    assert_eq!(typed.key("cmd+j"), None);
    let full = typed.key("cmd+k").expect("there is no room");
    assert!(full.contains("100 loads and tasks already"), "{full}");
    assert_eq!(typed.key("cmd+l"), None);
    assert_eq!(typed.log(), "instead;");
}

#[test]
fn a_list_in_a_field_can_be_the_arguments_of_a_program() {
    let typed = typed(
        "open = function(view)
           view.fields.command = { 'kubectl', 'logs' }
           zeno.exec(view.fields.command, { on_exit = function() end })
         end,",
    );
    assert_eq!(typed.fault(), None);
    assert_eq!(typed.programs(), ["kubectl logs"]);
}

/// The guide puts `ran.error` into what it says to the person.
#[test]
fn a_program_that_was_not_started_says_why() {
    let mut typed = typed(
        "open = function(view)
           view:task('it', function() note(view, 'it: ' .. run('git').error) end)
         end,",
    );
    typed.end_program(0, &failed("exec_limit"));
    assert_eq!(typed.log(), "it: Too many programs of this plugin are waiting already.;");
}
