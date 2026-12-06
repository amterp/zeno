local t = require("muster.test")

t.case("the plugin is told how the daemon started", function()
  t.eq(t.run_action("greet", {}).stdout, "hello, world")
  t.restart()
  t.handoff()
  t.eq(t.run_action("greet", { name = "you" }).stdout, "hello, you")
end)

t.case("an action is given the pane it runs for", function()
  local otter = t.pane{ callsign = "otter" }
  t.config{ greeting = "howdy" }
  t.eq(t.run_action("greet", {}, { pane = otter }).stdout, "howdy, world from otter")
  local unknown = t.run_action("greet", { shout = true })
  t.eq(unknown.exit, 2)
end)

t.case("a command reads its flags and reports a failure", function()
  t.eq(t.run_command("toy --times 2").stdout, "toy\ntoy\n")
  t.eq(t.run_command("toy --times many").exit, 2)
  local failed = t.run_command("toy fail")
  t.eq(failed.exit, 1)
  t.eq(failed.stderr, "the toy broke")
  assert(t.run_command("toy --help").stdout:find("ticks", 1, true))
end)

t.case("every pane that opens is recorded, mirrored ones too", function()
  local otter = t.pane{ callsign = "otter" }
  t.pane{ callsign = "heron", machine = "devenv", owned = false }
  t.eq(t.records(), {
    { namespace = "seen", key = "first", pane = otter.id, durable = false, set_at_ms = os.time() * 1000,
      value = { callsign = "otter", owned = true } },
    { namespace = "seen", key = "first", pane = "p2", durable = false, set_at_ms = os.time() * 1000,
      value = { callsign = "heron", owned = false } },
  })
end)

t.case("another plugin's event is answered", function()
  t.emit("plugin.other.test.ping", { n = 7 })
  t.eq(t.emitted(), { { namespace = "test", name = "pong", at_ms = os.time() * 1000, value = { n = 7 } } })
end)

t.case("lost observations are followed by a resync", function()
  local otter = t.pane{ callsign = "otter" }
  t.drop_observations(1)
  t.facts(otter, { context_used = 95 })
  t.expect_no_intent()
  t.facts(otter, { context_used = 95 })
  t.expect_intent{ intent = "compact" }
end)
