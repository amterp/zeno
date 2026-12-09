-- Compacting past `compact_at`. Each case names the daemon's Rust unit test it replaced where it
-- replaced one (crates/muster-daemon/src/compaction.rs before the policy moved here).
local t = require("muster.test")

local function agent(fields)
  local pane = {
    callsign = "otter", harness = "claude", session = "s1", state = "idle",
    can = { compact = true, compact_focus = true, clear = true },
  }
  for key, value in pairs(fields or {}) do pane[key] = value end
  return t.pane(pane)
end

-- the_threshold_compacts_once_per_crossing
t.case("compacts once per crossing", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 70 })
  t.expect_no_intent()
  t.facts(otter, { context_used = 80 })
  local first = t.expect_intent{
    intent = "compact", pane = otter, unless = { "pending" },
    expect = { context_generation = otter.context_generation, compacting_itself = false },
  }
  t.finish(first, "done")
  t.facts(otter, { context_used = 95 })
  t.expect_no_intent()
  t.facts(otter, { context_used = 30 })
  t.expect_no_intent()
  t.facts(otter, { context_used = 85 })
  local second = t.expect_intent{ intent = "compact", pane = otter }
  t.eq(second.operation, first.operation)
  assert(second.submission ~= first.submission, "the crossing submits a new use of the name")
end)

t.case("logs a compaction when it completes", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 85 })
  local asked = t.expect_intent{ intent = "compact", pane = otter }
  local function completions()
    local count = 0
    for _, logged in ipairs(t.logged()) do
      if logged.event == "plugin.compaction.compacted" then count = count + 1 end
    end
    return count
  end
  t.eq(completions(), 0)
  t.finish(asked, "done")
  t.eq(completions(), 1)
end)

t.case("a threshold under 1 is off, and a fraction is rounded as the daemon shows it", function()
  t.config{ compact_at = 0 }
  local otter = agent()
  t.facts(otter, { context_used = 5 })
  t.expect_no_intent()
  t.config{ compact_at = 80.4 }
  t.facts(otter, { context_used = 80 })
  t.expect_intent{ intent = "compact", pane = otter }
end)

t.case("asking again while the compaction is in flight asks nothing", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 85 })
  t.expect_intent{ intent = "compact", pane = otter }
  t.facts(otter, { context_used = 90 })
  t.expect_no_intent()
end)

t.case("no threshold crosses nothing, and turning one on starts afresh", function()
  local otter = agent()
  t.facts(otter, { context_used = 99 })
  t.expect_no_intent()
  t.config{ compact_at = 80 }
  t.expect_intent{ intent = "compact", pane = otter }
end)

t.case("a pane's own threshold beats the root's", function()
  t.config{ compact_at = 50 }
  local otter = agent()
  local heron = agent{ callsign = "heron" }
  t.pane_config(heron, { compact_at = "none" })
  t.facts(heron, { context_used = 90 })
  t.expect_no_intent()
  t.facts(otter, { context_used = 60 })
  t.expect_intent{ intent = "compact", pane = otter }
end)

-- The threshold-off half of an_ask_outranks_the_threshold_and_survives_it_being_turned_off: the
-- other half, a person's ask outranking the plugin's, is the daemon's and stays in Rust.
t.case("turning compact_at off takes back only the plugin's own compaction", function()
  t.config{ compact_at = 50 }
  local otter = agent()
  t.facts(otter, { context_used = 60 })
  local asked = t.expect_intent{ intent = "compact", pane = otter }
  t.config{ compact_at = "none" }
  t.expect_cancel(asked.operation)
  t.config{ compact_at = 90 }
  t.expect_no_intent()
end)

t.case("a person's compaction that replaced the plugin's counts as the crossing", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 85 })
  local asked = t.expect_intent{ intent = "compact", pane = otter }
  t.finish(asked, "superseded")
  t.facts(otter, { context_used = 86 })
  t.expect_no_intent()
end)

t.case("a compaction refused because one is pending counts as the crossing", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 85 })
  local asked = t.expect_intent{ intent = "compact", pane = otter }
  t.finish(asked, "refused", "pending")
  t.facts(otter, { context_used = 86 })
  t.expect_no_intent()
end)

t.case("a compaction nobody answered is asked again under its name", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 85 })
  local first = t.expect_intent{ intent = "compact", pane = otter }
  t.advance("10m")
  t.advance("4s")
  t.expect_no_intent()
  t.advance("1s")
  local again = t.expect_intent{ intent = "compact", pane = otter, operation = first.operation }
  t.finish(again, "done")
  t.facts(otter, { context_used = 86 })
  t.expect_no_intent()
end)

t.case("a harness that cannot compact is not asked to", function()
  t.config{ compact_at = 80 }
  local otter = agent{ can = { compact = false } }
  t.facts(otter, { context_used = 95 })
  t.expect_no_intent()
end)

t.case("a pane with no agent is not judged", function()
  t.config{ compact_at = 80 }
  local shell = t.pane{ callsign = "shell" }
  t.facts(shell, { context_used = 95 })
  t.expect_no_intent()
end)

t.case("a context compacting by itself is left to it", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.update_pane(otter, { facts = { context_used = 95 }, compacting_itself = true })
  t.expect_no_intent()
end)

t.case("a pane crossing twice in ten minutes is compacted twice", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 85 })
  local asked = t.expect_intent{ intent = "compact", pane = otter }
  t.finish(asked, "done")
  t.session(otter, "s1", "compacted")
  t.facts(otter, { context_used = 20 })
  t.advance("5m")
  t.facts(otter, { context_used = 81 })
  t.expect_intent{ intent = "compact", pane = otter }
end)

t.case("a clear that kept its session id starts afresh even when its event was lost", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 85 })
  local asked = t.expect_intent{ intent = "compact", pane = otter }
  t.finish(asked, "done")
  t.drop_observations(1)
  t.session(otter, "s1", "cleared")
  t.facts(otter, { context_used = 90 })
  t.expect_intent{ intent = "compact", pane = otter }
end)

t.case("a compaction a restart dropped is asked again", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 85 })
  t.expect_intent{ intent = "compact", pane = otter }
  t.restart()
  t.expect_intent{ intent = "compact", pane = otter }
end)

t.case("a compaction refused for the pane's rate is asked again a minute later", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 90 })
  local asked = t.expect_intent{ intent = "compact", pane = otter }
  t.finish(asked, "refused", "rate_limited")
  t.expect_no_intent()
  t.advance("1m")
  t.expect_intent{ intent = "compact", pane = otter }
end)

t.case("a rate limit at submission schedules a retry without an ending", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.refuse("rate_limited")
  t.facts(otter, { context_used = 90 })
  t.eq(t.calls(), 1)
  t.refuse(nil)
  t.advance("59s")
  t.expect_no_intent()
  t.advance("1s")
  t.expect_intent{ intent = "compact", pane = otter }
end)

t.case("a threshold back under the context while its cancel is on its way compacts", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 90 })
  local asked = t.expect_intent{ intent = "compact", pane = otter }
  t.config{ compact_at = 95 }
  t.expect_cancel(asked.operation)
  t.config{ compact_at = 80 }
  local again = t.expect_intent{ intent = "compact", pane = otter, operation = asked.operation }
  assert(again.submission ~= asked.submission, "the new crossing starts while the old one ends")
  t.finish(asked, "cancelled")
  t.expect_no_intent()
  t.finish(again, "done")
  t.facts(otter, { context_used = 91 })
  t.expect_no_intent()
end)

t.case("a pane the plugin is turned off for is not compacted, even when settings change", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.pane_config(otter, { enabled = false })
  t.facts(otter, { context_used = 90 })
  t.expect_no_intent()
  t.config{ compact_at = 81 }
  t.expect_no_intent()
end)

t.case("turning the plugin off for a pane takes back its compaction not yet typed", function()
  t.config{ compact_at = 80 }
  local otter = agent()
  t.facts(otter, { context_used = 90 })
  local asked = t.expect_intent{ intent = "compact", pane = otter }
  t.pane_config(otter, { enabled = false })
  t.expect_cancel(asked.operation)
end)

t.case("compacts at a count of tokens, once per crossing", function()
  t.config{ compact_at_tokens = 400000 }
  local otter = agent()
  t.facts(otter, { context_tokens = 399999 })
  t.expect_no_intent()
  t.facts(otter, { context_tokens = 400000 })
  local first = t.expect_intent{ intent = "compact", pane = otter }
  t.finish(first, "done")
  t.facts(otter, { context_tokens = 420000 })
  t.expect_no_intent()
end)

t.case("a threshold in both units fires on whichever the context reaches first", function()
  t.config{ compact_at = 80, compact_at_tokens = 400000 }
  local otter = agent()
  t.facts(otter, { context_used = 40, context_tokens = 400000 })
  t.expect_intent{ intent = "compact", pane = otter }
  local wren = agent{ callsign = "wren" }
  t.facts(wren, { context_used = 80, context_tokens = 160000 })
  t.expect_intent{ intent = "compact", pane = wren }
end)

t.case("a token threshold of none is off", function()
  t.config{ compact_at_tokens = "none" }
  local otter = agent()
  t.facts(otter, { context_tokens = 900000 })
  t.expect_no_intent()
end)
