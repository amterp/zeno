local t = require("muster.test")

t.case("a pane blocked for five minutes is brought to the person", function()
  local otter = t.pane{ callsign = "otter" }
  t.state(otter, "blocked")
  t.advance("299s")
  t.expect_no_intent()
  t.advance("1s")
  local told = t.expect_intent{ intent = "post", to = { "@human" }, pane = otter }
  assert(told.operation:find("nudge:" .. otter.id .. ":", 1, true), told.operation)
  assert(told.body:find("otter has been blocked", 1, true), told.body)
end)

t.case("a pane that stops being blocked is not mentioned", function()
  local otter = t.pane{ callsign = "otter" }
  t.state(otter, "blocked")
  t.advance("1m")
  t.state(otter, "working")
  t.advance("10m")
  t.expect_no_intent()
end)

t.case("the wait is a setting", function()
  t.config{ nudge_after = "30s" }
  local otter = t.pane{ callsign = "otter" }
  t.state(otter, "blocked")
  t.advance("30s")
  t.expect_intent{ intent = "post", to = { "@human" } }
end)

t.case("a nudge survives a restart and a handoff", function()
  local otter = t.pane{ callsign = "otter" }
  t.state(otter, "blocked")
  t.advance("2m")
  t.restart()
  t.advance("2m")
  t.handoff()
  t.expect_no_intent()
  t.advance("1m")
  t.expect_intent{ intent = "post", to = { "@human" }, pane = otter }
end)

t.case("a nudge for a closed pane waits for it to reopen", function()
  local otter = t.pane{ callsign = "otter" }
  t.state(otter, "blocked")
  t.close(otter)
  t.advance("10m")
  t.expect_no_intent()
  t.pane{ id = otter.id, callsign = "otter", state = "blocked" }
  t.advance("1s")
  t.expect_intent{ intent = "post", to = { "@human" }, pane = otter }
end)

t.case("a nudge for a forgotten pane is dropped", function()
  local otter = t.pane{ callsign = "otter" }
  t.state(otter, "blocked")
  t.close(otter)
  t.forget(otter)
  t.advance("10m")
  t.expect_no_intent()
end)

t.case("minutes are counted, and a missed stretch is not caught up in a burst", function()
  t.advance("3m")
  t.eq(t.run_command{ "toy", "ticks", "--json" }.json, { ticks = 3 })
end)
