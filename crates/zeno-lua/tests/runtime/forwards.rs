//! The `zeno.forward` functions.

use zeno_lua::forward::ForwardChange;
use zeno_lua::host::Intent;

use crate::bench::Bench;
use crate::harness::run;

#[test]
fn each_forward_verb_says_which_ends_it_joins_or_which_pane_it_opens() {
    let mut bench = Bench::running(
        "zeno.on('pane.facts', function(ev)
           zeno.forward.add{ machine = 'devenv', listen = 8080, to = '3000' }
           zeno.forward.add{ machine = 'devenv', listen = '/tmp/a', to = 22, reverse = true }
           zeno.forward.remove('f1')
           zeno.forward.remove({ id = 'f2' }, { operation = 'tidy' })
           zeno.forward.open(zeno.pane(ev.pane))
           zeno.forward.open('otter', { port = 3000 })
         end)",
    );
    let otter = bench.pane("otter");
    bench.facts(&otter, serde_json::json!({}));
    assert!(bench.logged("plugin.handler.error").is_empty());
    let asked: Vec<_> = bench
        .host
        .recorded()
        .submissions
        .iter()
        .map(|submission| match &submission.intent {
            Intent::Forward { change, .. } => change.clone(),
            unexpected => panic!("{unexpected:?}"),
        })
        .collect();
    let add = |listen: &str, to: &str, reverse| ForwardChange::Add {
        machine: "devenv".into(),
        reverse,
        listen: listen.into(),
        to: to.into(),
    };
    let open = |port| ForwardChange::Open { pane: "id-otter".into(), port };
    assert_eq!(
        asked,
        [
            add("8080", "3000", false),
            add("/tmp/a", "22", true),
            ForwardChange::Remove { id: "f1".into() },
            ForwardChange::Remove { id: "f2".into() },
            open(None),
            open(Some(3000)),
        ]
    );
}

#[test]
fn a_plugin_is_tested_against_forwards_and_the_ends_a_daemon_gives_them() {
    let plugin = r#"
        local function tried(call)
          local ok, problem = pcall(call)
          return { raised = not ok and tostring(problem) or nil }
        end
        zeno.action("list", {}, function()
          local rows, why = zeno.forward.list("devenv")
          return { json = { rows = rows, why = why } }
        end)
        zeno.action("wrong", {}, function()
          return { json = {
            tried(function() zeno.forward.add{ machine = "devenv", listen = 1 } end).raised,
            tried(function() zeno.forward.add{ machine = "devenv", listen = true, to = 1 } end).raised,
            tried(function() zeno.forward.open("otter", { port = 70000 }) end).raised,
            tried(function() zeno.forward.remove() end).raised,
            tried(function()
              zeno.forward.open("otter", { expect = { state = "idle" } })
            end).raised,
          } }
        end)
        zeno.on("pane.facts", function(ev)
          zeno.forward.open(ev.pane, { operation = "view" })
          zeno.forward.add{ operation = "db", machine = "devenv", listen = 0, to = 5432 }
        end)
        zeno.on("intent.ended", function(ev)
          zeno.emit("forwarded", "ended", { ev.operation, ev.id or "none", ev.listen or "none",
            ev.url or "none" })
        end)
    "#;
    let cases = r#"
        t.case("the forwards a test sets", function()
          t.eq(#t.run_action("list").json.rows, 0)
          t.forwards{
            { machine = "devenv", listen = "127.0.0.1:1", to = "127.0.0.1:2" },
            { id = "x", machine = "other", listen = "/a", to = "/b", active = false },
          }
          local rows = t.run_action("list").json.rows
          t.eq({ #rows, rows[1].id, rows[1].active, rows[1].listen },
               { 1, "forward-1", true, "127.0.0.1:1" })
          t.forwards()
          t.eq(t.run_action("list").json.why, "unsupported")
        end)
        t.case("what cannot be a forward raises", function()
          local raised = t.run_action("wrong").json
          for index, why in ipairs{ "`to` is required", "`listen` must be a port",
              "`port` is at most 65535", "expected a forward or its id", "guard" } do
            assert(raised[index]:find(why, 1, true), raised[index])
          end
        end)
        t.case("endings carry the forward", function()
          local otter = t.pane{ callsign = "otter" }
          t.facts(otter, { context_used = 1 })
          t.finish("view", "done", { url = "http://127.0.0.1:3000/" })
          t.finish("db", "done", { id = "f", listen = "127.0.0.1:9" })
          local said = {}
          for index, each in ipairs(t.emitted()) do said[index] = each.value end
          t.eq(said, { { "view", "none", "none", "http://127.0.0.1:3000/" },
                       { "db", "f", "127.0.0.1:9", "none" } })
        end)
    "#;
    let report = run("0.10", plugin, cases);
    assert!(report.passed(), "{}", report.render());
}
