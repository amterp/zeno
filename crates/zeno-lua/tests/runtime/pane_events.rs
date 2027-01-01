//! What a pane type listens for, times and starts, which ends with its pane
//! (`docs/pane-types.md`, section 4.4).

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use zeno_lua::host::{ExecResult, PANE_EXEC_CONCURRENCY};
use zeno_lua::pane_code::{Behavior, CameAt, Place, Told};
use zeno_verbs::{Ending, Reason};

use crate::bench::Bench;
use crate::pane_code::{Recorder, Typed, source, start};

/// A type whose key `cmd+j` does `does`, and whose `open` begins with `opens`. `note(view, text)`
/// adds to its field `log`.
fn noting(opens: &str, does: &str) -> String {
    format!(
        "local function note(view, text) view.fields.log = view.fields.log .. text .. ';' end
         return {{ content = 'shell', fields = {{ log = {{ type = 'string', default = '' }} }},
           open = function(view) {opens} end,
           keys = {{ ['cmd+j'] = function(view) {does} end }} }}",
    )
}

fn log_of(shown: &Arc<Recorder>) -> String {
    shown.0.lock().unwrap().fields["log"].as_str().unwrap_or_default().to_string()
}

#[test]
fn an_event_of_the_plugin_reaches_its_other_panes_and_its_init() {
    let mut bench = Bench::new();
    let init = "zeno.on('plugin.shells.said.hello', function(event)
                  print('init heard ' .. event.value.from)
                  zeno.emit('told', 'back', {})
                end)";
    let text = noting(
        "zeno.on('plugin.shells.said.hello', function(event) note(view, event.value.from) end)
         zeno.on('plugin.shells.told.back', function() note(view, 'back') end)",
        "zeno.emit('said', 'hello', { from = view.pane })",
    );
    bench.load(&[source(&[("init.lua", init), ("panes/it.lua", &text)])]);
    let one = bench.pane("one");
    let two = bench.pane("two");
    let (first, first_shown) = start(&bench, &one, json!({}), json!({}));
    let (_second, second_shown) = start(&bench, &two, json!({}), json!({}));
    first.tell(Told::Key {
        chord: "cmd+j".to_string(),
        came: CameAt::now(),
        place: Place::default(),
    });
    bench.runtime.tend();
    assert_eq!(bench.printed(), [format!("init heard {}", one.id)]);
    assert_eq!(log_of(&first_shown), "back;", "it does not hear itself");
    assert_eq!(log_of(&second_shown), format!("{};back;", one.id));
}

#[test]
fn a_type_listens_from_open_only_and_leaves_what_outlives_it_to_init() {
    for (does, saying) in [
        ("zeno.on('pane.closed', print)", "zeno.on is called in the type's `open`, and nowhere"),
        (
            "zeno.action('go', { title = 'Go' }, print)",
            "zeno.action belongs to init.lua, which runs once for the plugin",
        ),
        ("zeno.schedule({ key = 'go', after = '1m' })", "zeno.schedule belongs to init.lua"),
    ] {
        let typed = Typed::new(&noting("", does));
        let said = typed.key("cmd+j").unwrap_or_else(|| panic!("`{does}` is refused"));
        assert!(said.contains(saying), "`{does}`: {said}");
    }
}

#[test]
fn timers_run_as_the_pane_s_other_handlers_do_and_end_with_the_pane() {
    let mut typed = Typed::new(&noting(
        "zeno.every('10s', function() note(view, 'every') end)",
        "zeno.after('4s', function() note(view, 'after') end)",
    ));
    typed.key("cmd+j");
    typed.bench.advance(Duration::from_secs(5));
    assert_eq!(typed.fields(), json!({ "log": "after;" }));
    typed.bench.advance(Duration::from_secs(16));
    assert_eq!(typed.fields(), json!({ "log": "after;every;every;" }));
    typed.key("cmd+j");
    typed.code.tell(Told::Closing { restarts: false });
    typed.bench.advance(Duration::from_mins(1));
    assert_eq!(typed.fields(), json!({ "log": "after;every;every;" }));
}

#[test]
fn a_handler_that_fails_leaves_the_timers_as_they_were() {
    let mut typed = Typed::new(&noting(
        "view.scratch.kept = zeno.after('5s', function() note(view, 'kept') end)",
        "view.scratch.kept:cancel()
         zeno.after('3s', function() note(view, 'undone') end)
         error('boom', 0)",
    ));
    assert_eq!(typed.key("cmd+j").as_deref(), Some("boom"));
    typed.bench.advance(Duration::from_secs(10));
    assert_eq!(typed.fields(), json!({ "log": "kept;" }));
}

#[test]
fn a_timer_that_fails_is_undone_and_said_in_the_pane() {
    let mut typed = Typed::new(&noting(
        "zeno.after('1s', function() note(view, 'half') error('no answer', 0) end)",
        "",
    ));
    typed.bench.advance(Duration::from_secs(2));
    assert_eq!(typed.fields(), json!({ "log": "" }));
    assert_eq!(typed.shown().notice.as_deref(), Some("no answer"));
}

#[test]
fn a_pane_hears_how_its_own_calls_ended_under_the_names_it_gave_them() {
    let mut bench = Bench::new();
    let init = "zeno.on('intent.ended', function(event) print('init ' .. event.operation) end)";
    let text = noting(
        "zeno.on('intent.ended', function(event)
           note(view, event.operation .. ' ' .. event.outcome)
         end)",
        "zeno.pane(view.pane):close({ operation = 'shut' })",
    );
    bench.load(&[source(&[("init.lua", init), ("panes/it.lua", &text)])]);
    let one = bench.pane("one");
    let two = bench.pane("two");
    let (first, first_shown) = start(&bench, &one, json!({}), json!({}));
    let (second, second_shown) = start(&bench, &two, json!({}), json!({}));
    for code in [&first, &second] {
        code.tell(Told::Key {
            chord: "cmd+j".to_string(),
            came: CameAt::now(),
            place: Place::default(),
        });
    }
    assert_eq!(bench.host.recorded().submissions.len(), 2);
    bench.finish(2, Ending::refused(Reason::Cannot));
    assert_eq!(log_of(&first_shown), "", "the call is the other pane's");
    assert_eq!(log_of(&second_shown), "shut refused;");
    first.tell(Told::Closing { restarts: false });
    bench.finish(1, Ending::refused(Reason::Cannot));
    assert!(bench.printed().is_empty(), "init.lua gave no call that name");
}

#[test]
fn a_program_with_on_exit_runs_beside_the_pane_and_ends_with_it() {
    let mut typed = Typed::new(&noting(
        "",
        "zeno.exec({ 'sleep', '1' }, { on_exit = function(result) note(view, result.stdout) end })",
    ));
    let done = ExecResult { stdout: b"slept".to_vec(), exit_code: Some(0), ..Default::default() };
    typed.bench.host.expect_exec(Duration::from_secs(1), done.clone());
    typed.bench.host.expect_exec(Duration::from_secs(1), done);
    typed.key("cmd+j");
    let (_, asked) = typed.bench.host.exec_requests().pop().expect("one program");
    assert_eq!(asked.state_concurrency, Some(PANE_EXEC_CONCURRENCY));
    typed.bench.advance(Duration::from_secs(1));
    let (id, result) = typed.bench.host.take_exec().expect("it has ended");
    typed.bench.runtime.exec_finished(id, &result);
    assert_eq!(typed.fields(), json!({ "log": "slept;" }));

    typed.key("cmd+j");
    typed.code.tell(Told::Closing { restarts: false });
    typed.bench.advance(Duration::from_secs(1));
    assert!(typed.bench.host.take_exec().is_none(), "it was stopped");
    assert_eq!(typed.fields(), json!({ "log": "slept;" }));
}

#[test]
fn a_type_hears_of_new_settings_when_its_plugin_does() {
    let mut bench = Bench::new();
    let text = noting(
        "zeno.on('config.changed', function() note(view, tostring(zeno.config.enabled)) end)",
        "",
    );
    let init = "zeno.on('config.changed', print)";
    bench.load(&[source(&[("init.lua", init), ("panes/it.lua", &text)])]);
    let pane = bench.pane("shell");
    let (_code, shown) = start(&bench, &pane, json!({}), json!({}));
    let shells = bench.settings.plugins.entry("shells".to_string()).or_default();
    shells.root.insert("enabled".to_string(), json!(true));
    let settings = bench.settings.clone();
    bench.runtime.configure(&settings);
    assert_eq!(log_of(&shown), "true;");
}
