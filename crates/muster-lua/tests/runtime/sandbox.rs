use muster_lua::host::FakeClock;
use muster_lua::loader::{Layer, PluginSource};
use serde_json::json;

use crate::bench::{Bench, plugin};

#[test]
fn a_plugin_cannot_reach_the_machine_or_load_code() {
    Bench::running(
        "for _, name in ipairs{ 'io', 'debug', 'package', 'load', 'dofile', 'loadfile', \
                                'collectgarbage', 'warn' } do \
           assert(_G[name] == nil, name) \
         end \
         assert(os.execute == nil and os.getenv == nil and os.remove == nil and os.exit == nil) \
         assert(string.dump == nil)",
    );
}

#[test]
fn compiled_lua_is_refused() {
    let refused = PluginSource::in_memory(
        "name = \"x\"\napi = \"0.2\"\n",
        &[("init.lua", "\u{1b}Lua")],
        Layer::Local,
    )
    .unwrap_err();
    assert!(refused.0.contains("compiled Lua"), "{refused}");
}

#[test]
fn require_reaches_only_the_plugins_own_files() {
    let source = PluginSource::in_memory(
        "name = \"subject\"\napi = \"0.2\"\n",
        &[
            ("lib/words.lua", "return { hello = 'hi' }"),
            (
                "init.lua",
                "assert(require('lib.words').hello == 'hi') \
                 assert(require('lib.words') == require('lib.words')) \
                 for name, why in pairs{ ['../secret'] = 'not a module name', \
                     ['/etc/passwd'] = 'not a module name', ['lib.missing'] = 'not found', \
                     ['muster.test'] = 'only in a plugin\\'s tests' } do \
                   local ok, problem = pcall(require, name) \
                   assert(not ok and problem:find(why, 1, true), problem) \
                 end",
            ),
        ],
        Layer::Local,
    )
    .unwrap();
    let mut bench = Bench::new();
    let reports = bench.load(&[source]);
    assert!(bench.loaded("subject"), "{reports:?}");
}

#[test]
fn the_time_a_plugin_reads_is_the_runtimes_clock() {
    let mut bench = Bench::running(
        "muster.store:set('at', { time = os.time(), now_ms = muster.now_ms(), day = os.date('!%F') })",
    );
    assert_eq!(
        bench.stored("subject")["global"]["at"],
        json!({ "time": FakeClock::START_MS / 1000, "now_ms": FakeClock::START_MS, "day": "2026-01-01" })
    );
}

#[test]
fn print_goes_to_the_log_and_a_log_record_carries_its_plugin() {
    let bench = Bench::running(
        "print('loaded', 2) muster.log.warn('odd', { pane = 'otter', count = 3 }) \
         local ok, why = pcall(muster.log.info, 'x', { level = 'high' }) \
         assert(not ok and why:find('already has `level`', 1, true), why)",
    );
    assert_eq!(bench.printed(), ["loaded\t2"]);
    let odd = &bench.logged("plugin.subject.odd")[0];
    assert_eq!(
        (odd["plugin"].as_str(), odd["pane"].as_str(), odd["count"].as_str()),
        ("subject", "otter", "3")
    );
}

#[test]
fn a_handler_cannot_register_and_what_a_plugin_reads_is_read_only() {
    let mut bench = Bench::running(
        "muster.on('pane.opened', function(ev) \
           local pane = muster.pane(ev.pane) \
           for what, change in pairs{ \
             ['a pane is read-only'] = function() pane.state = 'idle' end, \
             ['settings is read-only'] = function() muster.config.x = 1 end, \
             ['called from init.lua'] = function() muster.on('pane.facts', print) end, \
             ['called from init.lua '] = function() muster.every('1s', print) end, \
           } do \
             local ok, why = pcall(change) \
             assert(not ok and why:find(what:gsub(' $', ''), 1, true), why) \
           end \
           print(pane.callsign, tostring(pane)) \
         end)",
    );
    bench.pane("otter");
    assert_eq!(
        bench.printed(),
        ["otter\tpane id-otter"],
        "{:?}",
        bench.logged("plugin.handler.error")
    );
}

#[test]
fn an_error_names_the_file_and_line_it_was_raised_at() {
    let mut bench = Bench::new();
    bench.load(&[plugin("subject", "local x = 1\nerror('no good')")]);
    let failed = &bench.logged("plugin.load_failed")[0];
    assert_eq!(failed["error"], "init.lua:2: no good");
    assert!(!bench.loaded("subject"));

    bench.load(&[plugin("subject", "muster.on('pane.facts' function() end)")]);
    let failed = &bench.logged("plugin.load_failed")[1];
    assert!(failed["error"].starts_with("init.lua:1:"), "{failed:?}");
}
