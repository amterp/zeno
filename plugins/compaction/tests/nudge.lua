-- Telling an agent to compact itself past `nudge_at`. Each case names the Rust unit test it
-- replaced where it replaced one (crates/muster-daemon/src/compaction.rs and
-- messages/compact_nudges.rs before the policy moved here).
local t = require("muster.test")

local function agent(fields)
  local pane = {
    callsign = "otter", harness = "claude", session = "s1", state = "idle",
    can = { compact = true, compact_focus = true, clear = true },
  }
  for key, value in pairs(fields or {}) do pane[key] = value end
  return t.pane(pane)
end

-- The compaction among what `nudges` last looked through, for a case to end.
local compaction

local function nudges()
  local found = {}
  for _, asked in ipairs(t.intents()) do
    if asked.intent == "post" then table.insert(found, asked) else compaction = asked end
  end
  return found
end

-- a_nudge_is_owed_once_per_crossing
t.case("nudges once per crossing", function()
  t.config{ compact_at = 85, nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 50 })
  t.expect_no_intent()
  t.facts(otter, { context_used = 62 })
  local first = t.expect_intent{
    intent = "post", pane = otter, unless = { "pending" },
    expect = { context_generation = otter.context_generation, compacting_itself = false },
  }
  t.finish(first, "done")
  t.facts(otter, { context_used = 70 })
  t.expect_no_intent()
  t.facts(otter, { context_used = 30 })
  t.facts(otter, { context_used = 61 })
  local second = t.expect_intent{ intent = "post", pane = otter }
  t.eq(second.operation, first.operation)
  assert(second.submission ~= first.submission, "the crossing submits a new use of the name")
end)

-- a_nudge_that_could_not_be_posted_is_owed_again_and_said_once
t.case("a refused nudge is tried again in a minute and logged once", function()
  t.config{ nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 62 })
  local asked = t.expect_intent{ intent = "post" }
  t.finish(asked, "gave_up", "unreachable")
  t.expect_no_intent()
  t.advance("1m")
  asked = t.expect_intent{ intent = "post", operation = asked.operation }
  t.finish(asked, "gave_up", "unreachable")
  local said = 0
  for _, logged in ipairs(t.logged()) do
    if logged.event == "plugin.compaction.nudge_not_posted" then said = said + 1 end
  end
  t.eq(said, 1)
end)

t.case("a refused nudge keeps its retry time across a handoff", function()
  t.config{ nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 62 })
  local asked = t.expect_intent{ intent = "post", pane = otter }
  t.finish(asked, "gave_up", "unreachable")
  t.advance("20s")
  t.handoff()
  t.advance("39s")
  t.expect_no_intent()
  t.advance("1s")
  t.expect_intent{ intent = "post", pane = otter, operation = asked.operation }
end)

-- no_nudge_is_owed_while_a_compaction_waits_or_with_no_threshold
t.case("no nudge at or past compact_at, or with no threshold", function()
  t.config{ compact_at = 85, nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 90 })
  t.eq(#nudges(), 0, "about to be compacted")
  t.finish(compaction, "done")
  t.config{ compact_at = 85 }
  t.facts(otter, { context_used = 70 })
  t.eq(#nudges(), 0, "the threshold went")
end)

t.case("a nudge refused while a compaction is pending is tried again after a minute", function()
  t.config{ nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 62 })
  local asked = t.expect_intent{ intent = "post" }
  t.finish(asked, "refused", { guard = "pending" })
  t.advance("59s")
  t.facts(otter, { context_used = 63 })
  t.expect_no_intent()
  t.advance("1s")
  t.expect_intent{ intent = "post", operation = asked.operation }
end)

t.case("an agent compacting by itself takes back a nudge not yet posted", function()
  t.config{ nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 62 })
  local asked = t.expect_intent{ intent = "post" }
  t.update_pane(otter, { facts = { context_used = 63 }, compacting_itself = true })
  t.expect_cancel(asked.operation)
  t.finish(asked, "cancelled")
  t.expect_no_intent()
end)

t.case("the compaction threshold cancels a queued nudge and remembers a posted one", function()
  t.config{ compact_at = 85, nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 62 })
  local queued = t.expect_intent{ intent = "post", pane = otter }
  t.facts(otter, { context_used = 90 })
  local compact = t.expect_intent{ intent = "compact", pane = otter }
  t.expect_cancel(queued.operation)
  t.finish(queued, "cancelled")
  t.finish(compact, "done")
  t.facts(otter, { context_used = 70 })
  local posted = t.expect_intent{ intent = "post", pane = otter, operation = queued.operation }
  t.finish(posted, "done")
  t.facts(otter, { context_used = 90 })
  local again = t.expect_intent{ intent = "compact", pane = otter }
  t.finish(again, "done")
  t.facts(otter, { context_used = 70 })
  t.expect_no_intent()
end)

-- a_threshold_raised_past_the_context_can_be_crossed_and_nudged_again
t.case("a threshold raised past the context can be crossed and nudged again", function()
  t.config{ nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 65 })
  local asked = t.expect_intent{ intent = "post" }
  t.finish(asked, "done")
  t.config{ nudge_at = 80 }
  t.expect_no_intent()
  t.facts(otter, { context_used = 85 })
  t.expect_intent{ intent = "post" }
end)

-- a_new_session_of_the_context_can_be_nudged_again
t.case("a new session of the context can be nudged again", function()
  t.config{ nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 62 })
  local asked = t.expect_intent{ intent = "post" }
  t.finish(asked, "done")
  t.session(otter, "s2", "new")
  t.facts(otter, { context_used = 61 })
  t.expect_intent{ intent = "post" }
end)

-- a_handover_carries_that_the_agent_was_nudged
t.case("a handoff carries that the agent was nudged", function()
  t.config{ nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 62 })
  local asked = t.expect_intent{ intent = "post" }
  t.finish(asked, "done")
  t.handoff()
  t.facts(otter, { context_used = 63 })
  t.expect_no_intent()
end)

-- A restart raises the pane's context: whatever agent comes back, a resumed one included, starts
-- one this plugin has not judged.
t.case("an agent nudged before a restart is nudged again", function()
  t.config{ nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 62 })
  local asked = t.expect_intent{ intent = "post" }
  t.finish(asked, "done")
  t.restart()
  t.facts(otter, { context_used = 63 })
  t.expect_intent{ intent = "post" }
end)

t.case("a nudge answered after its pane closed is posted again once the pane comes back", function()
  t.config{ nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 62 })
  local asked = t.expect_intent{ intent = "post" }
  t.close(otter)
  t.finish(asked, "done")
  t.restart()
  local back = agent{ id = otter.id, context_generation = otter.context_generation + 1 }
  t.facts(back, { context_used = 63 })
  t.expect_intent{ intent = "post" }
end)

t.case("a harness that cannot compact is not nudged", function()
  t.config{ nudge_at = 60 }
  local otter = agent{ can = { compact = false } }
  t.facts(otter, { context_used = 70 })
  t.expect_no_intent()
end)

-- the_nudge_gives_the_command_and_says_when_to_ignore_it
t.case("the nudge gives the command and says when to ignore it", function()
  t.config{ nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 61.6 })
  t.eq(nudges()[1].body,
    "Your context is 62% full, past the 60% this pane is set to be reminded at. If you have not "
      .. "compacted since this was sent, compact yourself at your next clean break: "
      .. "`muster pane compact <what to keep> --then <prompt to carry on>`.")
end)

-- an_agent_whose_compaction_takes_no_focus_is_given_the_command_without_one
t.case("an agent whose compaction takes no focus is given the command without one", function()
  t.config{ nudge_at = 60 }
  local otter = agent{ can = { compact = true, compact_focus = false } }
  t.facts(otter, { context_used = 62 })
  local body = nudges()[1].body
  assert(body:find("`muster pane compact --then <prompt to carry on>`.", 1, true), body)
end)

-- it_names_the_compaction_muster_does_itself_only_when_there_is_one
t.case("it names the compaction Muster does itself only when there is one", function()
  t.config{ compact_at = 85, nudge_at = 60 }
  local otter = agent()
  t.facts(otter, { context_used = 62 })
  local body = nudges()[1].body
  assert(body:sub(-#" Muster compacts you itself at 85%.") == " Muster compacts you itself at 85%.",
    body)
end)

t.case("a nudge at a count of tokens says the count", function()
  t.config{ nudge_at_tokens = 300000, compact_at = 85, compact_at_tokens = 400000 }
  local otter = agent()
  t.facts(otter, { context_used = 30, context_tokens = 300000 })
  t.eq(nudges()[1].body,
    "Your context holds 300000 tokens, past the 300000 tokens this pane is set to be reminded "
      .. "at. If you have not compacted since this was sent, compact yourself at your next clean "
      .. "break: `muster pane compact <what to keep> --then <prompt to carry on>`. Muster "
      .. "compacts you itself at 85% or 400000 tokens.")
end)

t.case("a nudge in tokens still comes before a compaction in percent", function()
  t.config{ compact_at = 85, nudge_at_tokens = 300000 }
  local otter = agent()
  t.facts(otter, { context_used = 60, context_tokens = 310000 })
  t.eq(#nudges(), 1)
  t.facts(otter, { context_used = 86, context_tokens = 330000 })
  t.eq(#nudges(), 0, "past the compaction, the nudge is taken back")
end)
