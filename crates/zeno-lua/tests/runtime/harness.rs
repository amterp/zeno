//! The test library's own promises: a case runs against a loaded plugin, and a fixture shows
//! the plugin what a daemon would.

use zeno_lua::loader::{Layer, PluginSource};
use zeno_lua::testing;
use zeno_lua::{PLUGIN_API, PLUGIN_API_MINIMUM};

pub(crate) fn run(api: &str, init: &str, cases: &str) -> testing::Report {
    let manifest = format!("name = \"subject\"\nversion = \"1.0.0\"\napi = \"{api}\"\n");
    let tests = format!("local t = require('zeno.test')\n{cases}");
    let source = PluginSource::in_memory(
        &manifest,
        &[("init.lua", init), ("tests/cases.lua", &tests)],
        Layer::Local,
    )
    .unwrap();
    testing::run(&source)
}

pub(crate) fn passes(init: &str, cases: &str) {
    let report = run("0.3", init, cases);
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_case_fails_when_the_plugin_was_not_loaded() {
    let report = run("1.0", "", "t.case('quiet', function() t.pane{} t.expect_no_intent() end)");
    assert!(!report.passed());
    assert!(
        report.render().contains(&format!(
            "the plugin was not loaded: needs_api. It declares API 1.0. This Zeno serves \
             {PLUGIN_API_MINIMUM} through {PLUGIN_API}."
        )),
        "{}",
        report.render()
    );
}

#[test]
fn a_read_is_delivered_after_the_holding_it_changed() {
    passes(
        "zeno.on('msg.read', function() zeno.emit('test', 'saw', { first = zeno.holding()[1].first }) end)",
        "t.case('read', function()
           t.pane{ callsign = 'otter' }
           local group = t.group{ members = { 'otter' } }
           t.post{ group = group.group, author = 'heron', body = 'one' }
           t.post{ group = group.group, author = 'heron', body = 'two' }
           t.holding('otter', group, { first = 1 })
           t.read('otter', group, 1)
           t.eq(t.emitted(), { { namespace = 'test', name = 'saw', at_ms = os.time() * 1000, value = { first = 2 } } })
         end)",
    );
}

#[test]
fn a_plugin_can_see_only_its_own_unread_posts_by_zeno() {
    let report = run(
        "0.5",
        r#"
          zeno.action("holds", { title = "Holdings" }, function()
            local default = zeno.holding{ pane = "p1" }
            local own = zeno.holding{ pane = "p1", own = true }
            return { json = { default = #default, own = #own, first = own[1] and own[1].first } }
          end)
        "#,
        r#"
          t.case("plugin posts", function()
            local pane = t.pane{ id = "p1", callsign = "otter" }
            local inbox = t.group{ members = { "otter" } }
            t.post{ group = inbox.group, author = "@zeno", to = { "otter" } }
            t.post{ group = inbox.group, author = "@zeno", to = { "otter" }, via_plugin = "stalls" }
            local first = t.post{
              group = inbox.group, author = "@zeno", to = { "otter" }, via_plugin = "subject",
            }
            local second = t.post{
              group = inbox.group, author = "@zeno", to = { "otter" }, via_plugin = "subject",
            }
            t.eq(t.run_action("holds").json, { default = 0, own = 1, first = first })
            t.read(pane, inbox, first)
            t.eq(t.run_action("holds").json, { default = 0, own = 1, first = second })
            t.read(pane, inbox, second)
            t.eq(t.run_action("holds").json, { default = 0, own = 0 })
          end)
        "#,
    );
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_state_set_to_what_it_already_is_tells_the_plugin_nothing() {
    passes(
        "zeno.on('pane.state', function(ev) zeno.emit('test', 'state', { to = ev.to }) end)",
        "t.case('state', function()
           local otter = t.pane{ callsign = 'otter' }
           t.state(otter, 'working')
           t.state(otter, 'working')
           t.state(otter, 'working', 'screen')
           t.eq(#t.emitted(), 2)
         end)",
    );
}

#[test]
fn program_status_fixtures_publish_pane_changes_and_derive_display_state() {
    passes(
        r#"
          local function record(ev)
            local pane = zeno.pane(ev.pane)
            zeno.emit("test", "status", {
              reports = pane.program_status,
              state = pane.state,
              display = pane.display_state,
              source = pane.display_state_source,
              selected = pane.display_program_status_id,
              changed = ev.changed,
            })
          end
          zeno.on("pane.opened", record)
          zeno.on("pane.changed", record)
        "#,
        r#"
          t.case("program reports", function()
            local build = { id = "build", state = "working", progress_percent = 25 }
            local command = { id = "@command", state = "working", source = "osc133", since_ms = 50 }
            local pane = t.pane{ program_status = { command, build } }
            t.eq(pane.program_status[2], build)
            local opened = t.emitted()[1].value
            t.eq(opened.reports[2].progress_percent, 25)
            t.eq(opened.reports[2].source, "osc7501")
            t.eq(opened.state, "unknown")
            t.eq(opened.display, "working")
            t.eq(opened.source, "osc7501")
            t.eq(opened.selected, "build")

            t.update_pane(pane, { program_status = { command } })
            local updated = t.emitted()[2].value
            t.eq(updated.changed, { "display_program_status_id", "display_state_source", "program_status" })
            t.eq(updated.display, "working")
            t.eq(updated.source, "osc133")
            t.eq(updated.selected, "@command")
            t.update_pane(pane, { program_status = { command } })
            t.eq(#t.emitted(), 2)

            t.update_pane(pane, { program_status = {} })
            local cleared = t.emitted()[3].value
            t.eq(cleared.display, "unknown")
            t.eq(cleared.source, "process")
            t.eq(cleared.selected, nil)
          end)

          t.case("trusted root report", function()
            local pane = t.pane{
              harness = "claude",
              program_status = { { id = "", state = "error" }, { id = "child", state = "blocked" } },
            }
            t.eq(t.emitted()[1].value.display, "unknown")
            t.update_pane(pane, { trust_osc_7501 = true })
            t.eq(t.emitted()[2].value.display, "error")
            t.eq(t.emitted()[2].value.selected, "")
            t.state(pane, "idle", "hook")
            t.eq(t.emitted()[3].value.display, "idle")
            t.eq(t.emitted()[3].value.source, "hook")
          end)
        "#,
    );
}

#[test]
fn a_fixture_turn_supplies_the_episode_a_plugin_reads() {
    passes(
        "zeno.on('pane.turn', function(ev)
           local turn = zeno.pane(ev.pane).turn
           zeno.emit('test', 'turn', { number = turn.number, since_ms = turn.since_ms, by = turn.by })
         end)",
        "t.case('turn', function()
           local otter = t.pane{ callsign = 'otter' }
           t.turn(otter, { number = 17, by = 'message' })
           local first = t.emitted()[1].value
           t.eq(first.number, 17)
           t.eq(first.by, 'message')
           t.eq(first.since_ms, t.now_ms())
           local accepted = pcall(t.turn, otter, { by = 'bogus' })
           assert(not accepted)
           t.eq(#t.emitted(), 1)
           t.turn(otter, {})
           local second = t.emitted()[2].value
           assert(second.number > first.number)
           t.eq(second.by, 'typed')
         end)",
    );
}

#[test]
fn a_tag_a_plugin_sets_is_one_its_filters_match() {
    passes(
        "zeno.on('pane.opened', function(ev)
           local pane = zeno.pane(ev.pane)
           if pane.name == 'shop' then pane:tag('deployable') end
         end)
         zeno.action('unmark', { title = 'Unmark' }, function()
           for _, pane in ipairs(zeno.panes()) do pane:untag('deployable') end
         end)
         zeno.action('list', { title = 'List' }, function()
           local names = {}
           for _, pane in ipairs(zeno.panes{ tag = 'deployable' }) do
             names[#names + 1] = pane.name .. ' by ' .. pane.tags[1].plugin
           end
           return table.concat(names, ', ')
         end)",
        "t.case('tags', function()
           t.pane{ name = 'shop' }
           t.pane{ name = 'notes' }
           assert(t.run_action('list').stdout:match('^shop by %S+$'))
           t.run_action('unmark')
           t.eq(t.run_action('list').stdout, '')
         end)",
    );
}

#[test]
fn an_action_reads_the_selection_and_a_reader_of_panes_cannot_ask_for_one() {
    passes(
        "zeno.action('quote', { title = 'Quote', pane = 'optional', when = { selection = true } }, function(ctx)
           return '> ' .. (ctx.selection or 'nothing')
         end)
         zeno.action('list', { title = 'List' }, function()
           return select(2, pcall(zeno.panes, { selection = true }))
         end)",
        "t.case('selection', function()
           local otter = t.pane{}
           t.eq(t.run_action('quote', {}, { pane = otter, selection = 'one\\ntwo' }).stdout, '> one\\ntwo')
           t.eq(t.run_action('quote', {}, { pane = otter }).stdout, '> nothing')
           assert(t.run_action('list').stdout:find(\"only for an action's `when`\", 1, true))
           local ok, why = pcall(t.run_action, 'list', {}, { selection = 'one' })
           assert(not ok and tostring(why):find('never given a selection', 1, true), why)
         end)",
    );
}

const REMEMBERS: &str = "zeno.on('pane.opened', function(ev)
    zeno.store:set('opened', (zeno.store:get('opened') or 0) + 1)
    local pane = zeno.pane(ev.pane)
    pane:decorate('mark', { kind = 'badge', text = 'new' })
    pane:set_record('seen', 'kept', { n = 1 }, { durable = true })
    pane:set_record('seen', 'passing', { n = 1 })
  end)
  zeno.action('opened', { title = 'Opened' }, function() return tostring(zeno.store:get('opened')) end)";

/// A pane with no harness - a shell, a canvas, a pane whose agent exited - has no `can`, in a
/// test as in a daemon, so a plugin that reads it unguarded fails its test rather than only live.
#[test]
fn a_pane_with_no_directory_has_none_in_lua() {
    passes(
        "zeno.on('pane.opened', function(ev)
           zeno.emit('test', 'opened', { directory = zeno.pane(ev.pane).directory })
         end)
         zeno.on('pane.moved', function(ev)
           zeno.emit('test', 'moved', { from = ev.from, to = ev.to })
         end)
         zeno.on('pane.closed', function(ev)
           zeno.emit('test', 'closed', { directory = ev.last.directory })
         end)",
        "local function last() return t.emitted()[#t.emitted()].value end
         t.case('read and heard', function()
           local pane = t.pane{ directory = '' }
           t.eq({ pane.directory, last().directory }, {})
           t.update_pane(pane, { directory = '/work' })
           t.eq(last(), { to = '/work' })
           t.update_pane(pane, { directory = t.null })
           t.eq(last(), { from = '/work' })
           t.close(pane)
           t.eq(last().directory, nil)
         end)
         t.case('left out', function()
           t.eq(t.pane{}.directory, '/home/test/project')
           t.eq(t.pane{ content = 'web' }.directory, nil)
           t.eq(t.pane{ content = 'rows', directory = '/work' }.directory, '/work')
         end)",
    );
}

#[test]
fn a_pane_without_a_harness_has_no_can() {
    passes(
        "zeno.watch_panes({ 'pane.harness' }, {}, function(pane)
           zeno.emit('test', 'can', { has = pane.can ~= nil })
         end)",
        "t.case('can', function()
           t.eq(t.pane{}.can, nil)
           t.eq(t.pane{ can = { compact = true } }.can, nil)
           local agent = t.pane{ harness = 'claude' }
           t.eq(agent.can.compact, false)
           t.eq(t.pane{ harness = 'claude', can = { compact = true } }.can.compact, true)
           t.update_pane(agent, { harness = t.null })
           local emitted = t.emitted()
           t.eq(emitted[#emitted].value, { has = false })
         end)",
    );
    passes(
        "zeno.watch_panes({ 'pane.state' }, {}, function(pane)
           if pane.can.compact then zeno.emit('test', 'compacts', {}) end
         end)",
        "t.case('unguarded', function()
           t.pane{}
           local failed = {}
           for _, logged in ipairs(t.logged()) do
             if logged.event == 'plugin.handler.error' then
               for _, value in pairs(logged.fields) do
                 if tostring(value):find(\"field 'can'\", 1, true) then table.insert(failed, value) end
               end
             end
           end
           t.eq(#failed, 1)
         end)",
    );
}

#[test]
fn a_handoff_carries_what_a_failed_save_left_in_memory() {
    passes(
        REMEMBERS,
        "t.case('handoff', function()
           t.fail_saves(true)
           t.pane{ callsign = 'otter' }
           t.handoff()
           t.eq(t.run_action('opened').stdout, '1')
         end)",
    );
}

#[test]
fn a_restart_keeps_only_the_records_the_plugin_asked_to_keep() {
    passes(
        REMEMBERS,
        "t.case('restart', function()
           local otter = t.pane{ callsign = 'otter' }
           t.eq(#t.decorations(otter), 1)
           t.eq(#t.records(), 2)
           t.restart()
           t.eq(t.decorations(otter), {})
           local records = t.records()
           t.eq(#records, 1)
           t.eq(records[1].key, 'kept')
           t.eq(records[1].durable, true)
         end)",
    );
}

/// A plugin that calls one compaction for each report, under the name the report gives, and
/// says in events what each call returned and how each try ended.
const CALLS: &str = "zeno.on('pane.facts', { scope = 'all' }, function(ev)
    local pane = zeno.pane(ev.pane)
    local model = pane.facts and pane.facts.model
    local intent = pane:compact{ operation = model and model ~= '' and model or 'c' }
    zeno.emit('test', 'called', {
      submission = intent.submission, outcome = intent.outcome, reason = intent.reason,
      already = intent.already,
    })
  end)
  zeno.on('pane.state', function() zeno.cancel('c') end)
  zeno.on('intent.ended', function(ev)
    zeno.emit('test', 'ended', {
      submission = ev.submission, operation = ev.operation, outcome = ev.outcome,
      reason = ev.reason, guard = ev.guard, step = ev.step,
    })
  end)";

/// What `CALLS` emitted since the test last looked, each as its name and its value.
pub(crate) const SAID: &str = "local seen = 0
  local function said()
    local all, new = t.emitted(), {}
    for at = seen + 1, #all do new[#new + 1] = { all[at].name, all[at].value } end
    seen = #all
    return new
  end";

/// The lines a compaction or a clear types at an agent's prompt are refused offline as a daemon
/// refuses them when it comes to act: each try ends `refused` with `invalid`.
#[test]
fn a_line_a_daemon_cannot_type_ends_the_try_refused_in_a_test_too() {
    passes(
        "local asked = {
           long = { focus = string.rep('é', 32768) .. 'x' },
           fits = { focus = string.rep('é', 32768),
             then_prompt = 'one\\n' .. string.rep('y', 65532) },
           newline = { focus = 'keep\\nthis' },
           long_then = { then_prompt = 'one\\n' .. string.rep('y', 65533) },
           clear_then = { clear = true, then_prompt = string.rep('y', 65537) },
           nul_then = { then_prompt = 'one' .. string.char(0) .. 'two' },
           esc_then = { then_prompt = 'one' .. string.char(27) .. 'two' },
           shell = { focus = string.rep('x', 65537) },
         }
         zeno.on('pane.opened', { scope = 'all' }, function(ev)
           local pane = zeno.pane(ev.pane)
           local lines = asked[pane.callsign]
           if lines.clear then
             pane:clear{ operation = pane.callsign, then_prompt = lines.then_prompt }
           else
             pane:compact{ operation = pane.callsign, focus = lines.focus,
               then_prompt = lines.then_prompt }
           end
         end)
         zeno.on('intent.ended', function(ev)
           zeno.emit('test', 'ended', { operation = ev.operation, outcome = ev.outcome,
             reason = ev.reason })
         end)",
        &format!(
            "{SAID}
         t.case('refused', function()
           for _, callsign in ipairs({{ 'long', 'newline', 'long_then', 'clear_then',
               'nul_then', 'esc_then' }}) do
             t.pane{{ callsign = callsign, harness = 'claude' }}
             t.expect_intent{{ operation = callsign }}
             t.eq(said(), {{ {{ 'ended', {{ operation = callsign, outcome = 'refused',
               reason = 'invalid' }} }} }}, callsign)
           end
           t.pane{{ callsign = 'fits', harness = 'claude' }}
           t.eq(said(), {{}}, 'a 64 KiB focus and multiline prompt are accepted')
           t.expect_intent{{ intent = 'compact', operation = 'fits' }}
           -- A daemon refuses a pane that runs no agent before it reads the line.
           t.pane{{ callsign = 'shell' }}
           t.eq(said(), {{}}, 'left for the test to finish, as no_agent')
           t.expect_intent{{ intent = 'compact', operation = 'shell' }}
         end)"
        ),
    );
}

#[test]
fn a_test_ends_a_call_with_what_the_method_returned() {
    let plugin = r#"
      zeno.action("add", { title = "Add", pane = "required" }, function(ctx)
        zeno.pane.call(ctx.pane, "add", { by = 1 }, { operation = "add" })
      end)
      zeno.action("write", { title = "Write", pane = "required" }, function(ctx)
        zeno.canvas.write(ctx.pane, { operation = "write", kind = "markdown", body = "text" })
      end)
      zeno.on("intent.ended", function(ev)
        zeno.store:set(ev.operation, { result = ev.result, revision = ev.revision })
      end)
      zeno.action("ended", { title = "Ended", args = { of = { type = "string" } } }, function(ctx)
        return { json = zeno.store:get(ctx.args.of) }
      end)
    "#;
    let cases = r#"
        local function ended(of) return t.run_action("ended", { of = of }).json end
        local function refused(saying, ...)
          local ok, why = pcall(t.finish, ...)
          assert(not ok and why:find(saying, 1, true), tostring(why))
        end
        t.case("a call", function()
          local otter = t.pane{ callsign = "otter" }
          t.run_action("add", {}, { pane = otter })
          local call = t.expect_intent{ intent = "call", operation = "add" }
          refused("a `result` takes a `revision`", call, "done", { result = 3 })
          refused("is text, such as", call, "done", { revision = 3 })
          refused("`done`", call, "refused", { result = 3, revision = "a.1" })
          refused("no other detail field", call, "done", { result = 3, revision = "a.1", pane = "p" })
          refused("no other detail field", call, "done",
            { result = 3, revision = "a.1", helpers = { "p" } })
          local task = { id = "p1", callsign = "otter", title = "task" }
          t.finish(call, "done", { result = { first = task, all = { task } }, revision = "a.1" })
          t.eq(ended("add"), { result = { first = task, all = { task } }, revision = "a.1" })
        end)
        t.case("a call that returned what reads like a pane", function()
          t.run_action("add", {}, { pane = t.pane{ callsign = "otter" } })
          local task = { id = "p1", callsign = "otter", title = "task" }
          t.finish("add", "done", { result = task, revision = "a.1" })
          t.eq(ended("add"), { result = task, revision = "a.1" })
        end)
        t.case("a call that returned nothing", function()
          t.run_action("add", {}, { pane = t.pane{ callsign = "otter" } })
          t.finish("add", "done", { revision = "a.2" })
          t.eq(ended("add"), { revision = "a.2" })
        end)
        t.case("the write of a canvas", function()
          local board = t.pane{ callsign = "board", canvas = { kind = "markdown" } }
          t.run_action("write", {}, { pane = board })
          refused("only a `zeno.pane.call`", "write", "done", { revision = "a.1" })
          t.finish("write", "done", { revision = 2 })
          t.eq(ended("write"), { revision = 2 })
        end)
    "#;
    let report = run("0.14", plugin, cases);
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_repeat_meets_the_rule_a_daemon_keeps_for_an_operation() {
    passes(
        CALLS,
        &format!(
            "{SAID}
         t.case('repeats', function()
           local otter = t.pane{{ callsign = 'otter' }}
           local heron = t.pane{{ callsign = 'heron' }}
           t.facts(otter, {{}})
           t.facts(otter, {{}})
           t.eq(said(), {{ {{ 'called', {{ submission = 1 }} }}, {{ 'called', {{ submission = 1 }} }} }})
           t.eq(#t.intents(), 1, 'a call while its try is in flight submits nothing')

           t.facts(heron, {{}})
           t.eq(said(), {{ {{ 'called', {{ outcome = 'refused', reason = 'operation_reused' }} }} }})

           t.finish('c', 'refused', {{ guard = 'session' }})
           t.eq(said(), {{ {{ 'ended', {{ submission = 1, operation = 'c', outcome = 'refused',
             reason = 'guard', guard = 'session', step = 'line' }} }} }})
           t.facts(otter, {{}})
           t.expect_no_intent()
           t.advance('5s')
           said()
           t.facts(otter, {{}})
           local again = t.expect_intent{{ intent = 'compact', operation = 'c', submission = 2 }}
           t.finish(again, 'done')
           t.facts(otter, {{}})
           t.eq(said(), {{
             {{ 'called', {{ submission = 2 }} }},
             {{ 'ended', {{ submission = 2, operation = 'c', outcome = 'done', step = 'line' }} }},
             {{ 'called', {{ submission = 2, outcome = 'done', already = true }} }},
           }})
           t.expect_no_intent()
         end)"
        ),
    );
}

#[test]
fn a_try_nobody_answers_ends_unknown_at_its_deadline_and_a_repeat_begins_the_next() {
    passes(
        CALLS,
        &format!(
            "{SAID}
         t.case('no answer', function()
           local otter = t.pane{{ callsign = 'otter' }}
           t.facts(otter, {{}})
           t.advance('599s')
           t.eq(#said(), 1)
           t.advance('1s')
           t.eq(said(), {{ {{ 'ended', {{ submission = 1, operation = 'c', outcome = 'unknown',
             reason = 'no_answer', step = 'line' }} }} }})
           t.advance('5s')
           t.facts(otter, {{}})
           t.eq(said(), {{ {{ 'called', {{ submission = 2 }} }} }})
           t.finish('c', 'unknown', {{ reason = 'interrupted', step = 'then' }})
           t.facts(otter, {{}})
           t.eq(said()[2], {{ 'called', {{ submission = 2, outcome = 'unknown', reason = 'interrupted' }} }})
         end)"
        ),
    );
}

#[test]
fn a_try_for_a_machine_whose_link_is_down_waits_for_the_link_or_its_deadline() {
    passes(
        CALLS,
        &format!(
            "{SAID}
         t.case('link', function()
           local otter = t.pane{{ callsign = 'otter', machine = 'devenv', owned = false }}
           t.link('devenv', false)
           t.facts(otter, {{}})
           local ok, why = pcall(t.finish, 'c', 'done')
           assert(not ok and why:find('was never sent', 1, true), why)
           t.link('devenv', true)
           t.finish('c', 'done')
           t.eq(said()[2][2].outcome, 'done')

           t.link('devenv', false)
           t.facts(otter, {{ model = 'd' }})
           t.advance('10m')
           t.eq(said()[2], {{ 'ended', {{ submission = 2, operation = 'd', outcome = 'gave_up',
             reason = 'unreachable', step = 'line' }} }})
         end)"
        ),
    );
}

#[test]
fn panes_and_links_add_machines_to_the_plugin_test_world() {
    passes(
        r#"
          zeno.action("machines", { title = "Machines" }, function()
            local places = {}
            for _, machine in ipairs(zeno.machines()) do
              places[#places + 1] = { machine.daemon, machine.state }
            end
            return { json = places }
          end)
        "#,
        r#"
          t.case("machines", function()
            local function machines() return t.run_action("machines").json end
            t.pane{ machine = "devenv", owned = false }
            t.eq(machines(), { { "local", "current" }, { "devenv", "current" } })
            t.link("studio", false)
            t.eq(machines(), {
              { "local", "current" }, { "devenv", "current" }, { "studio", "unreachable" },
            })
            t.pane{ machine = "studio", owned = false }
            t.link("devenv", false)
            t.eq(machines(), {
              { "local", "current" }, { "devenv", "unreachable" }, { "studio", "unreachable" },
            })
            t.link("studio", true)
            t.link("devenv", true)
            t.eq(machines(), {
              { "local", "current" }, { "devenv", "current" }, { "studio", "current" },
            })
          end)
        "#,
    );
}

#[test]
fn a_cancel_is_no_intent_and_its_try_ends_as_the_test_says_the_daemon_ended_it() {
    passes(
        CALLS,
        &format!(
            "{SAID}
         t.case('cancel', function()
           local otter = t.pane{{ callsign = 'otter' }}
           t.facts(otter, {{}})
           t.expect_intent{{ intent = 'compact' }}
           t.state(otter, 'working')
           local ok, why = pcall(t.expect_no_intent)
           assert(not ok and why:find('the plugin cancelled `c`', 1, true), why)
           t.state(otter, 'idle')
           t.expect_cancel('c')
           t.eq(#said(), 1, 'a cancel has no ending of its own')
           t.finish('c', 'cancelled')
           t.eq(said(), {{ {{ 'ended', {{ submission = 1, operation = 'c', outcome = 'cancelled',
             step = 'line' }} }} }})
           t.facts(otter, {{}})
           t.expect_intent{{ intent = 'compact', submission = 2 }}
         end)"
        ),
    );
}

#[test]
fn a_restart_gives_up_what_this_daemon_had_queued_and_keeps_what_was_done() {
    passes(
        CALLS,
        &format!(
            "{SAID}
         t.case('restart', function()
           local otter = t.pane{{ callsign = 'otter' }}
           t.facts(otter, {{ model = 'kept' }})
           t.finish('kept', 'done')
           t.facts(otter, {{ model = 'c' }})
           said()
           t.restart()
           t.eq(said(), {{ {{ 'ended', {{ submission = 2, operation = 'c', outcome = 'gave_up',
             reason = 'restarted', step = 'line' }} }} }})
           t.advance('5s')
           t.facts(otter, {{ model = 'c' }})
           t.facts(otter, {{ model = 'kept' }})
           t.eq(said(), {{
             {{ 'called', {{ submission = 3 }} }},
             {{ 'called', {{ submission = 1, outcome = 'done', already = true }} }},
           }})
         end)"
        ),
    );
}

#[test]
fn an_ending_a_test_gives_is_checked_against_the_words_there_are() {
    let report = run(
        "0.3",
        CALLS,
        "t.case('words', function()
           local otter = t.pane{ callsign = 'otter' }
           t.facts(otter, {})
           t.finish('c', 'lost')
         end)",
    );
    assert!(!report.passed());
    assert!(report.render().contains("`lost` is not an outcome"), "{}", report.render());
}

#[test]
fn canvas_events_are_captured_offline_and_refuse_missing_or_non_html_panes() {
    let plugin = r#"
      zeno.action("push", { title = "Push", args = { pane = { type = "string" } } }, function(ctx)
        local pane = ctx.args.pane
        local sent, why = zeno.canvas.emit(pane, "line", { count = 1, text = "first", next = zeno.null })
        if not sent then return why end
        assert(zeno.canvas.emit(zeno.pane(pane), "end"))
        assert(zeno.canvas.emit(pane, "flag", false))
        local large, reason = zeno.canvas.emit(pane, "line", string.rep("x", 65536))
        assert(large == nil and reason == "invalid")
        local invalid = pcall(zeno.canvas.emit, pane, "line", function() end)
        assert(not invalid)
        return "sent"
      end)
    "#;
    passes(
        plugin,
        r#"
        t.case("capture HTML events", function()
          local canvas = t.pane{ id = "c1", callsign = "heron", canvas = { kind = "html" } }
          t.pane{ callsign = "paper", canvas = { kind = "markdown" } }
          t.eq(t.run_action("push", { pane = "paper" }).stdout, "cannot")
          t.eq(t.run_action("push", { pane = "heron" }).stdout, "sent")
          t.close(canvas)
          t.eq(t.run_action("push", { pane = "c1" }).stdout, "no_pane")
          t.eq(t.canvas_events(), {
            { pane = "c1", name = "line", data = { count = 1, text = "first", next = t.null } },
            { pane = "c1", name = "end", data = t.null },
            { pane = "c1", name = "flag", data = false },
          })
          t.expect_no_intent()
        end)
        "#,
    );
}

#[test]
fn canvas_steps_and_opened_urls_are_captured_offline_and_refused_as_a_daemon_refuses_them() {
    let plugin = r#"
      zeno.action("step", { title = "Step", args = { pane = { type = "string" } } }, function(ctx)
        local pane = ctx.args.pane
        local moved, why = zeno.canvas.reload(pane)
        if not moved then return why end
        assert(zeno.canvas.back(zeno.pane(pane)) == true)
        assert(zeno.canvas.forward(pane) == true)
        return "moved"
      end)
      zeno.action("open", { title = "Open", args = { url = { type = "string" } } }, function(ctx)
        local opened, why = zeno.open_url(ctx.args.url)
        return opened and "opened" or why
      end)
      zeno.action("wrong", { title = "Wrong" }, function()
        local ok, why = pcall(zeno.open_url, 5)
        assert(not ok)
        return (tostring(why):match("zeno.open_url: [%w ]+"))
      end)
    "#;
    passes(
        plugin,
        r#"
        t.case("steps", function()
          local web = t.pane{ id = "c1", callsign = "heron", canvas = { kind = "url" } }
          t.pane{ callsign = "paper", canvas = { kind = "html" } }
          t.eq(t.run_action("step", { pane = "paper" }).stdout, "cannot")
          t.eq(t.run_action("step", { pane = "heron" }).stdout, "moved")
          t.close(web)
          t.eq(t.run_action("step", { pane = "c1" }).stdout, "no_pane")
          t.eq(t.canvas_steps(), {
            { pane = "c1", step = "reload" },
            { pane = "c1", step = "back" },
            { pane = "c1", step = "forward" },
          })
        end)
        t.case("URLs", function()
          t.eq(t.run_action("open", { url = "HTTPS://example.com/a" }).stdout, "opened")
          t.eq(t.run_action("open", { url = "file:///etc/passwd" }).stdout, "invalid")
          t.eq(t.opened_urls(), { "https://example.com/a" })
          t.eq(t.run_action("wrong").stdout, "zeno.open_url: expected a URL string")
          t.expect_no_intent()
        end)
        "#,
    );
}

#[test]
fn t_finish_carries_pane_callsign_and_revision_details_and_validates_them() {
    let plugin = r#"
        zeno.action("spawn_and_write", { title = "Spawn", pane = "required" }, function(ctx)
          local made = zeno.pane.new{ operation = "mk", helper_of = ctx.pane, await = true }
          local opened = zeno.canvas.open{ operation = "cv", kind = "markdown", body = "hi",
            beside = ctx.pane, await = true }
          local wrote = zeno.canvas.write(opened.pane, { operation = "wr", kind = "markdown",
            body = "next", await = true })
          return table.concat({
            made.pane, made.callsign,
            opened.pane, opened.callsign, tostring(opened.revision),
            tostring(wrote.revision),
          }, "|")
        end)
    "#;
    let report = run(
        "0.5",
        plugin,
        r#"
        t.case("details reach awaited intents and intent.ended", function()
          local otter = t.pane{ callsign = "otter" }
          local first = t.run_action("spawn_and_write", {}, { pane = otter })
          t.eq(first.waits, true)
          local mk = t.expect_intent{ intent = "new", operation = "mk" }
          t.finish(mk, "done", { pane = "p2", callsign = "heron" })
          local cv = t.expect_intent{ intent = "canvas_open", operation = "cv" }
          t.finish(cv, "done", { pane = "c1", callsign = "wren", revision = 1 })
          local wr = t.expect_intent{ intent = "canvas_write", operation = "wr" }
          t.finish(wr, "done", { revision = 3 })
          local ran = t.resumed()
          t.eq(ran.stdout, "p2|heron|c1|wren|1|3")
        end)

        t.case("detail validation rejects mismatched or mistyped fields", function()
          local otter = t.pane{ callsign = "otter" }
          t.run_action("spawn_and_write", {}, { pane = otter })
          local mk = t.expect_intent{ intent = "new", operation = "mk" }

          local ok, why = pcall(t.finish, mk, "refused", { pane = "p2", callsign = "heron" })
          assert(not ok and why:find("only valid on a `done` ending", 1, true), why)

          ok, why = pcall(t.finish, mk, "done", { pane = "p2" })
          assert(not ok and why:find("must be given together", 1, true), why)

          ok, why = pcall(t.finish, mk, "done", { callsign = "heron" })
          assert(not ok and why:find("must be given together", 1, true), why)

          ok, why = pcall(t.finish, mk, "done", { pane = 7, callsign = "heron" })
          assert(not ok and why:find("`pane` must be a string", 1, true), why)

          ok, why = pcall(t.finish, mk, "done", { revision = -1 })
          assert(not ok and why:find("non-negative integer", 1, true), why)

          ok, why = pcall(t.finish, mk, "done", { revision = 1.5 })
          assert(not ok and why:find("non-negative integer", 1, true), why)

          t.finish(mk, "done", { pane = "p2", callsign = "heron" })
        end)
        "#,
    );
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_plugin_test_sees_a_batch_as_one_intent_written_as_the_plugin_wrote_it() {
    let report = run(
        "0.7",
        r"
          zeno.action('pop', { title = 'Pop out' }, function(ctx)
            zeno.workspace.batch({
              { 'tab.zoom', 'second', panes = { 'p1' } },
              { 'window.set_sidebar', 'window-1', shown = false },
            }, { operation = 'pop' })
          end)
        ",
        r"
          t.case('batch', function()
            t.pane{ id = 'p1', callsign = 'otter' }
            t.run_action('pop')
            local got = t.intents()
            t.eq(#got, 1)
            t.eq(got[1].intent, 'workspace.batch')
            t.eq(got[1].operation, 'pop')
            t.eq(got[1].changes, {
              { verb = 'tab.zoom', tab = 'second', panes = { 'p1' } },
              { verb = 'window.set_sidebar', window = 'window-1', shown = false },
            })
            t.finish(got[1], 'done')
          end)
        ",
    );
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_batch_change_takes_its_options_by_name_or_as_a_third_table() {
    let report = run(
        "0.9",
        r"
          zeno.action('arrange', { title = 'Arrange' }, function()
            zeno.workspace.batch({
              { 'pane.move', 'otter', tab = 't2', split = 'right' },
              { 'pane.move', 'otter', { tab = 't2', split = 'right' } },
              { 'window.set_sidebar', 'window-1', { shown = false }, width_points = 200 },
              setmetatable({ 'window.focus', 'window-1' }, { __index = function() return false end }),
            }, { operation = 'arrange' })
          end)
          zeno.action('refused', { title = 'Refused' }, function()
            local said = {}
            for _, change in ipairs({
              { 'window.set_sidebar', 'window-1', { shown = false }, shown = true },
              { 'window.set_sidebar', 'window-1', 'hidden' },
              { 'window.set_sidebar', 'window-1', { false } },
              { 'window.set_sidebar', 'window-1', {}, {} },
              'tab.unzoom',
            }) do
              local ok, why = pcall(zeno.workspace.batch, { { 'tab.unzoom', 't1' }, change })
              said[#said + 1] = ok and 'accepted' or why
            end
            return table.concat(said, '\n')
          end)
        ",
        r"
          t.case('both shapes', function()
            t.pane{ id = 'p1', callsign = 'otter' }
            t.run_action('arrange')
            local changes = t.intents()[1].changes
            t.eq(changes[1], changes[2])
            t.eq(changes[1].tab, 't2')
            t.eq(changes[1].split, 'right')
            t.eq(changes[3].shown, false)
            t.eq(changes[3].width_points, 200.0)
            t.eq(changes[4].verb, 'window.focus')
          end)

          t.case('shapes it refuses', function()
            local said = t.run_action('refused').stdout
            for _, says in ipairs({
              'change 2 sets shown both by name and in its options table',
              'change 2 has a string third, where its options table goes',
              'change 2 has an option named by a number, not a string',
              'change 2 has an element at index 4, past the verb, the target and an options table',
              'change 2 is a string, not a table',
            }) do
              assert(said:find(says, 1, true), says .. ' in ' .. said)
            end
            local _, lines = said:gsub('{ verb, target, { name = value, ... } }', '')
            t.eq(lines, 5)
            t.expect_no_intent()
          end)
        ",
    );
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_refused_overlay_says_what_is_wrong_to_the_plugin_and_its_log() {
    let plugin = r#"
        local specs = {
          anchor = { at = { role = "window.chrome" }, card = { title = "Hi" } },
          shape = { at = { role = "window" }, crad = {} },
          fine = { at = { role = "window", position = "center" }, window = "window-1",
            card = { title = "Hi" } },
        }
        zeno.action("put", { title = "Put", args = { spec = { type = "string" } } }, function(ctx)
          local id, reason, detail = ui.overlay("guide", specs[ctx.args.spec])
          return tostring(id ~= nil) .. "|" .. (id and "" or reason .. "|" .. detail)
        end)
        zeno.action("respond", { title = "Respond" }, function()
          local ok, reason, detail = ui.respond("no-such-handle", 1, "next")
          return tostring(ok) .. "|" .. reason .. "|" .. detail
        end)
    "#;
    passes(
        plugin,
        r#"
        local ANCHOR = "at.role window.chrome needs window or tab to locate its window"
        local function put(spec) return t.run_action("put", { spec = spec }).stdout end
        local function refusals()
          local found = {}
          for _, logged in ipairs(t.logged()) do
            if logged.event == "plugin.overlay_refused" then table.insert(found, logged) end
          end
          return found
        end
        t.case("the sentence comes back", function()
          t.eq(put("anchor"), "false|invalid|" .. ANCHOR)
          assert(put("shape"):match("^false|invalid|.*crad"))
          assert(t.run_action("respond").stdout:match("^nil|stale|.+"))
        end)
        t.case("a repeated refusal is logged once until it changes or ends", function()
          put("anchor")
          put("anchor")
          t.eq(#refusals(), 1)
          t.eq(refusals()[1].fields.key, "guide")
          t.eq(refusals()[1].fields.reason, "invalid")
          t.eq(refusals()[1].fields.detail, ANCHOR)
          put("shape")
          t.eq(#refusals(), 2)
          t.eq(put("fine"), "true|")
          put("shape")
          t.eq(#refusals(), 3)
        end)
        "#,
    );
}

#[test]
fn overlays_follow_the_publisher_lifetime_and_deliver_feedback() {
    let report = run(
        "0.8",
        r#"
          local generation, seen
          zeno.action("publish", { title = "Publish" }, function()
            local id, why = ui.overlay("build", {
              at = { role = "window", position = "top_right" }, window = "window-1",
              card = { title = "Building", actions = { { id = "hide", label = "Hide" } } },
              ttl_ms = 1000,
            })
            assert(id, why)
            generation = id
            zeno.store:set("last_generation", generation)
          end)
          zeno.action("read", { title = "Read feedback" }, function()
            return { json = { generation = generation, seen = seen } }
          end)
          zeno.on("ui.feedback", function(e)
            assert(e.key == "build", tostring(e.key))
            assert(e.generation == generation, tostring(e.generation) .. "/" .. tostring(generation))
            seen = e.signal .. "/" .. (e.reason or e.origin or "")
            if e.button == "hide" then ui.remove_overlay("build") end
          end)
        "#,
        r#"
          t.case("feedback, reload, restart and expiry", function()
            t.run_action("publish")
            local first = t.overlays()[1].generation
            t.overlay_feedback("build", { signal = "visible", window = "window-1", generation = first })
            t.eq(t.run_action("read").json, { generation = first, seen = "visible/" })
            t.overlay_action("build", "hide")
            t.eq(#t.overlays(), 0)
            t.eq(t.run_action("read").json.seen, "ended/removed")
            t.run_action("publish")
            t.fail_saves(true)
            t.reload()
            t.eq(#t.overlays(), 0)
            t.run_action("publish")
            t.restart()
            t.eq(#t.overlays(), 0)
            t.run_action("publish")
            t.advance("1s")
            t.eq(#t.overlays(), 0)
            t.eq(t.run_action("read").json.seen, "ended/expired")
          end)
        "#,
    );
    assert!(report.passed(), "{}", report.render());
}

const READER: &str = r#"
  zeno.action("read", { title = "Read", args = { opts = { type = "string" } } }, function(ctx)
    local ok, read, why = pcall(zeno.pane.read, "otter", zeno.json.decode(ctx.args.opts))
    if not ok then return { json = { raised = tostring(read) } } end
    return { json = read or { refused = why } }
  end)
"#;

#[test]
fn a_test_sets_the_text_that_each_read_of_a_pane_finds() {
    let cases = r#"
        local function read(opts)
          return t.run_action("read", { opts = opts }).json
        end
        t.case("every way of choosing rows", function()
          local otter = t.pane{ callsign = "otter" }
          t.pane_text(otter, {
            rows = { "one", "Two", "two two", "", "" }, oldest_row = 10, turn_row = 11,
          })
          t.eq(read("{}"), { text = "one\nTwo\ntwo two", first_row = 10, rows = 3,
            oldest_row = 10, end_row = 15, turn_moved = false })
          t.eq(read('{"rows":1}').text, "two two")
          t.eq(read('{"newest":2}').first_row, 11)
          t.eq(read('{"from":0}').rows, 5)
          t.eq(read('{"from":9,"count":2}').text, "one")
          local trimmed = read('{"from":2,"count":3}')
          t.eq({ trimmed.text, trimmed.rows, trimmed.first_row }, { "", 0, 10 })
          local past = read('{"from":100}')
          t.eq({ past.text, past.rows, past.first_row }, { "", 0, 100 })
          local turn = read('{"turn":true}')
          t.eq({ turn.text, turn.turn_row }, { "Two\ntwo two", 11 })
          t.eq(read('{"find":"TWO"}'), { rows = { 11, 12 }, alternate = false })
        end)
        t.case("reads that fail", function()
          t.eq(read("{}").refused, "no_pane")
          local otter = t.pane{ callsign = "otter", machine = "devenv", owned = false }
          t.eq(read("{}").text, "")
          t.eq(read('{"turn":true}').refused, "cannot")
          t.link("devenv", false)
          t.eq(read("{}").refused, "unreachable")
        end)
        t.case("a canvas has no terminal", function()
          t.pane{ callsign = "otter", canvas = { kind = "html" } }
          t.eq(read("{}").refused, "invalid")
        end)
        t.case("options that do not go together raise", function()
          t.pane{ callsign = "otter" }
          for opts, why in pairs{
            ['{"rows":1,"turn":true}'] = "give one of",
            ['{"rows":1,"newest":1}'] = "give one of",
            ['{"count":1}'] = "`count` needs `from`",
            ['{"find":""}'] = "`find` must not be empty",
            ['{"rows":0}'] = "`rows` must be a whole number above 0",
            ['{"from":-1}'] = "`from` must be a row number",
            ['{"last":1}'] = "last",
          } do
            local raised = read(opts).raised
            assert(raised and raised:find(why, 1, true), opts .. ": " .. tostring(raised))
          end
        end)
    "#;
    let report = run("0.10", READER, cases);
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_test_sets_what_a_panes_type_declares_and_the_fields_it_has() {
    let plugin = r#"
      zeno.action("read", { title = "Read", args = { field = { type = "string" } } }, function(ctx)
        local described, why = zeno.pane.describe("otter")
        if not described then return { json = { refused = why } } end
        local held, unread = zeno.pane.get("otter", ctx.args.field)
        return { json = {
          methods = #described.methods, fields = held and held.fields, unread = unread,
          revision = held and held.revision,
        } }
      end)
    "#;
    let cases = r#"
        local function read(field) return t.run_action("read", { field = field }).json end
        t.case("what was set", function()
          local otter = t.pane{ callsign = "otter" }
          t.pane_type(otter, {
            description = { methods = { { name = "open", args = {} } } },
            fields = { path = "/tmp", rows = 3 }, revision = "a.4",
          })
          t.eq(read(), { methods = 1, fields = { path = "/tmp", rows = 3 }, revision = "a.4" })
          t.eq(read("path"), { methods = 1, fields = { path = "/tmp" }, revision = "a.4" })
          t.eq(read("size"), { methods = 1, unread = "invalid" })
        end)
        t.case("a pane with none set, and none at all", function()
          t.eq(read().refused, "no_pane")
          t.pane{ callsign = "otter", machine = "devenv", owned = false }
          t.eq(read().methods, 0)
          t.link("devenv", false)
          t.eq(read().refused, "unreachable")
        end)
    "#;
    let report = run("0.14", plugin, cases);
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_test_sets_the_items_of_a_panes_lists() {
    let plugin = r#"
      zeno.action("read", { title = "Read", args = { list = { type = "string" } } }, function(ctx)
        local page, why = zeno.pane.items("otter", ctx.args.list, { from = 2, limit = 1 })
        if not page then return { json = { refused = why } } end
        return { json = { list = page.list, from = page.from, items = page.items, of = page.total } }
      end)
    "#;
    let cases = r#"
        t.case("the items of a list", function()
          local function read(list) return t.run_action("read", { list = list }).json end
          local otter = t.pane{ callsign = "otter" }
          t.eq(read().refused, "invalid")
          local files = { { name = "a" }, { name = "b" }, { name = "c" } }
          t.pane_type(otter, { items = { files = files } })
          t.eq(read(), { list = "files", from = 2, items = { { name = "b" } }, of = 3 })
          t.pane_type(otter, { items = { files = files, marks = {} } })
          t.eq(read().refused, "invalid")
          t.eq(read("files").items, { { name = "b" } })
        end)
    "#;
    let report = run("0.14", plugin, cases);
    assert!(report.passed(), "{}", report.render());
}

const CLERK: &str = r#"
  zeno.action("history", { title = "History", args = { opts = { type = "string" } } }, function(ctx)
    local ok, page, why = pcall(zeno.msg.history, "plan", zeno.json.decode(ctx.args.opts))
    if not ok then return { json = { raised = tostring(page) } } end
    return { json = page or { refused = why } }
  end)
"#;

#[test]
fn a_test_sets_the_log_that_a_read_of_a_group_finds() {
    let cases = r#"
        local function history(opts)
          return t.run_action("history", { opts = opts }).json
        end
        local function numbers(opts)
          local found = {}
          for _, entry in ipairs(history(opts).entries) do found[#found + 1] = entry.number end
          return found
        end
        t.case("a range of a log, newest kept", function()
          t.group{ group = "plan" }
          t.group_log("plan", { held_after = 3, entries = {
            { made = { by = "otter" } },
            { joined = { who = "maple" } },
            { number = 8, post = { author = "otter", to = { "maple" }, body = "Ready?" } },
          } })
          t.eq(t.post{ group = "plan", author = "maple", body = "Yes" }, 9)
          t.eq(numbers("{}"), { 4, 5, 8, 9 })
          t.eq(numbers('{"after":4,"before":9}'), { 5, 8 })
          t.eq(numbers('{"before":1}'), {})
          local page = history('{"limit":2}')
          t.eq({ page.group, page.more, page.held_after, page.deleted }, { "plan", true, 3, false })
          t.eq({ page.entries[1].what, page.entries[1].post.body }, { "post", "Ready?" })
          t.eq(page.entries[2].post.author, "maple")
        end)
        t.case("a group with no log set has an empty one", function()
          t.group{ group = "plan" }
          t.eq(#history("{}").entries, 0)
        end)
        t.case("reads that fail", function()
          t.eq(history("{}").refused, "no_group")
          t.group{ group = "plan", owned = false, home = { machine = "devenv" } }
          t.link("devenv", false)
          t.eq(history("{}").refused, "unreachable")
        end)
        t.case("a deleted group", function()
          t.group{ group = "plan" }
          t.group_log("plan", { deleted = true })
          t.eq({ history("{}").deleted, #history("{}").entries }, { true, 0 })
        end)
        t.case("options that make no sense raise", function()
          for opts, why in pairs{
            ['{"limit":0}'] = "`limit` must be a whole number above 0",
            ['{"limit":1001}'] = "`limit` is at most 1000",
            ['{"after":-1}'] = "`after` must be an entry's number",
            ['{"through":1}'] = "through",
          } do
            local raised = history(opts).raised
            assert(raised and raised:find(why, 1, true), opts .. ": " .. tostring(raised))
          end
        end)
    "#;
    let report = run("0.10", CLERK, cases);
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn t_finish_accepts_empty_helpers_and_rejects_named_or_mixed_detail() {
    let plugin = r#"
        zeno.on("pane.opened", function(ev)
          zeno.pane.adopt(ev.pane, "parent", { operation = "adopt-op" })
        end)
        zeno.on("intent.ended", function(ev)
          zeno.emit("adopt", "done", { count = ev.helpers and #ev.helpers or -1 })
        end)
    "#;
    let cases = r#"
        t.case("empty helpers table finishes adopt done", function()
          t.pane{ id = "h1", callsign = "otter" }
          local asked = t.expect_intent{ intent = "adopt", operation = "adopt-op" }
          t.finish(asked, "done", { helpers = {} })
          local emitted = t.emitted()
          t.eq(emitted[#emitted].value.count, 0)
        end)
        t.case("named keys in helpers and mixed detail are refused", function()
          t.pane{ id = "h2", callsign = "birch" }
          local asked = t.expect_intent{ intent = "adopt", operation = "adopt-op" }
          local ok_named = pcall(t.finish, asked, "done", { helpers = { a = "h2" } })
          t.eq(ok_named, false)
          local ok_mixed = pcall(t.finish, asked, "done", { helpers = {}, message = "nope" })
          t.eq(ok_mixed, false)
          t.finish(asked, "done", { helpers = { "h2" } })
          local emitted = t.emitted()
          t.eq(emitted[#emitted].value.count, 1)
        end)
    "#;
    let report = run("0.10", plugin, cases);
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_test_answers_a_confirm_with_true_or_the_text_it_asks_for() {
    passes(
        r#"
        zeno.action("restart", { title = "Restart", interactive = true }, function()
          return tostring(ui.confirm{ title = "Restart?", tone = "warning" })
        end)
        zeno.action("drop", { title = "Drop", interactive = true }, function()
          return tostring(ui.confirm{ title = "Drop?", type_to_confirm = "production" })
        end)
        "#,
        r#"
        t.case("a plain confirm", function()
          local asked = t.run_action("restart", {}, { interactive = true })
          t.eq(asked.prompt, {
            id = asked.prompt.id, kind = "confirm", title = "Restart?", confirm = "Confirm",
            tone = "warning",
          })
          t.eq(t.answer_prompt(true).stdout, "true")
          t.run_action("restart", {}, { interactive = true })
          t.eq(t.dismiss_prompt().stdout, "nil")
          local ok, problem = pcall(t.answer_prompt, false)
          assert(not ok and tostring(problem):find("t.dismiss_prompt", 1, true), problem)
        end)
        t.case("a typed confirm", function()
          for typed, given in pairs({ production = "true", produc = "nil" }) do
            t.run_action("drop", {}, { interactive = true })
            t.eq(t.answer_prompt(typed).stdout, given)
          end
          t.run_action("drop", {}, { interactive = true })
          t.eq(t.answer_prompt(true).stdout, "nil")
        end)
        "#,
    );
}

#[test]
fn a_test_answers_a_pick_of_several_with_a_list() {
    passes(
        r#"
        zeno.action("restart", { title = "Restart", interactive = true }, function()
          local ids = ui.pick{
            title = "Which?", multiple = true,
            options = { "pricing", { id = "api", label = "API", detail = "changed", selected = true } },
          }
          return ids and #ids .. ":" .. table.concat(ids, ",") or "nil"
        end)
        zeno.action("color", { title = "Color", interactive = true }, function()
          return ui.pick{ title = "Color", options = { "red", "blue" } }
        end)
        "#,
        r#"
        local function restart() return t.run_action("restart", {}, { interactive = true }) end
        t.case("a pick of several", function()
          local asked = restart()
          t.eq(asked.prompt, {
            id = asked.prompt.id, kind = "pick", title = "Which?", multiple = true,
            options = {
              { id = "pricing", label = "pricing" },
              { id = "api", label = "API", detail = "changed", selected = true },
            },
          })
          t.eq(t.answer_prompt({ "api", "pricing" }).stdout, "2:pricing,api")
          restart()
          t.eq(t.answer_prompt({}).stdout, "0:")
          restart()
          t.eq(t.dismiss_prompt().stdout, "nil")
        end)
        t.case("the wrong shape of answer", function()
          restart()
          local ok, problem = pcall(t.answer_prompt, "api")
          assert(not ok and tostring(problem):find("a list of the ids", 1, true), problem)
          t.dismiss_prompt()
          local asked = t.run_action("color", {}, { interactive = true })
          t.eq(asked.prompt.options, { "red", "blue" })
          ok, problem = pcall(t.answer_prompt, { "red" })
          assert(not ok and tostring(problem):find("one answer, not a list", 1, true), problem)
          t.eq(t.answer_prompt("red").stdout, "red")
        end)
        "#,
    );
}
