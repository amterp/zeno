local t = require("muster.test")
local util = require("lib.util")

t.case("compacts once per crossing", function()
  local otter = t.pane{ callsign = "otter", harness = "claude", session = "s1", state = "idle" }

  t.facts(otter, { context_used = 81 })
  t.expect_intent{ intent = "compact", pane = otter, expect_session = "s1", unless_pending = true }

  t.facts(otter, { context_used = 85 })
  t.expect_no_intent()

  t.facts(otter, { context_used = 40 })
  t.finish("threshold", "done")
  t.facts(otter, { context_used = 82 })
  t.expect_intent{ intent = "compact", pane = otter, op = "threshold" }
end)

t.case("the threshold is a setting, and a pane can have its own", function()
  local otter = t.pane{ callsign = "otter" }
  local heron = t.pane{ callsign = "heron" }
  t.config{ compact_at = 50 }
  t.pane_config(heron, { compact_at = 90 })

  t.facts(otter, { context_used = 60 })
  t.expect_intent{ intent = "compact", pane = otter }
  t.facts(heron, { context_used = 60 })
  t.expect_no_intent()
end)

t.case("a pane the plugin is turned off for is left alone", function()
  local otter = t.pane{ callsign = "otter" }
  t.pane_config(otter, { enabled = false })
  t.facts(otter, { context_used = 99 })
  t.expect_no_intent()
end)

t.case("a setting of the wrong type is refused", function()
  local ok, why = pcall(t.config, { compact_at = "lots" })
  assert(not ok)
  assert(why:find("compact_at", 1, true), why)
end)

t.case("the outcome of a compaction is remembered, and a lost one is asked about again", function()
  local otter = t.pane{ callsign = "otter", machine = "devenv", owned = false }
  t.link("devenv", false)
  t.lose_next()
  t.facts(otter, { context_used = 90 })
  -- The first try was lost, so the plugin retried it, and that try was refused.
  local asked = t.intents()
  t.eq(#asked, 1)
  t.eq(asked[1].intent, "compact")
  t.restart()
  t.eq(t.run_command("toy ticks").stdout, "0 ticks\n")
end)

t.case("a decoration follows the context", function()
  local otter = t.pane{ callsign = "otter" }
  t.facts(otter, { context_used = 91 })
  t.eq(t.decorations(otter), { { key = "context", status = "context 91%", tone = "warn" } })
  t.facts(otter, { context_used = 10 })
  t.eq(t.decorations(otter), {})
end)

t.case("a plugin's own module is there for its tests", function()
  assert(util.over(80, 80))
  assert(not util.over(nil, 80))
end)
