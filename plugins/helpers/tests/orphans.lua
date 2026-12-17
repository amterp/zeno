local t = require("zeno.test")

local function helper(at_rest)
  local now_ms = t.now_ms()
  return t.pane{
    callsign = "maple", harness = "codex", parent = "p1", state = at_rest and "idle" or "working",
    orphan = { number = 4, parent = "p1", parent_closing = 2, parent_label = "otter", since_ms = now_ms },
    rest = at_rest and { number = 9, since_ms = now_ms } or nil,
  }
end

local function another_helper()
  return t.pane{
    callsign = "beech", harness = "codex", parent = "p1", state = "working",
    orphan = { number = 5, parent = "p1", parent_closing = 2, parent_label = "otter", since_ms = t.now_ms() },
  }
end

t.case("an orphan closes only after resting for the settle", function()
  t.reach(true)
  local pane = helper(true)
  t.advance("9s")
  t.expect_no_intent()
  t.advance("1s")
  t.expect_intent{
    intent = "close", with_parent = true, pane = pane, operation = "orphan:" .. pane.id .. ":4",
  }
end)

t.case("the person hears once about all the parent's helpers that are still running", function()
  t.reach(true)
  local first = helper(false)
  another_helper()
  t.advance("9s")
  t.expect_no_intent()
  t.advance("1s")
  local asked = t.expect_intent{
    intent = "post", to = { "@human" }, between = { "@human", "p1" }, pane = first,
  }
  assert(asked.body:find("2 of its helpers", 1, true))
  assert(asked.body:find("beech, maple", 1, true))
  t.eq(asked.expect.orphan, {
    number = 4, parent = "p1", parent_closing = 2, parent_label = "otter", kept = false,
  })
  t.finish(asked, "done")
  t.advance("1m")
  t.expect_no_intent()
end)

t.case("an orphan starting work before its guarded close gets another settle", function()
  t.reach(false)
  local pane = helper(true)
  t.advance("10s")
  local asked = t.expect_intent{ intent = "close", with_parent = true, pane = pane }
  t.finish(asked, "refused", { guard = "rest" })
  t.update_pane(pane, { state = "working", rest = t.null })
  t.update_pane(pane, { state = "idle", rest = { number = 10, since_ms = t.now_ms() } })
  t.advance("9s")
  t.expect_no_intent()
  t.advance("1s")
  t.expect_intent{ intent = "close", with_parent = true, pane = pane }
end)

t.case("an orphan notice is held while the person is out of reach", function()
  t.reach(false)
  local pane = helper(false)
  t.advance("15s")
  t.expect_no_intent()
  t.reach(true)
  local asked = t.expect_intent{ intent = "post", to = { "@human" }, pane = pane, track_reply = true }
  assert(asked.operation:find("orphans:p1:", 1, true), asked.operation)
end)

t.case("two unnumbered closings of a parent each tell the person once", function()
  local panes = {}
  for _, id in ipairs({ "p2", "p3" }) do
    panes[#panes + 1] = t.pane{ id = id, parent = "p1", harness = "codex", state = "working" }
  end
  for closing = 1, 2 do
    local since_ms = t.now_ms()
    for _, pane in ipairs(panes) do
      t.update_pane(pane, {
        orphan = { number = closing, parent = "p1", parent_closing = 0, since_ms = since_ms },
      })
    end
    t.advance("10s")
    local asked = t.expect_intent{
      intent = "post", to = { "@human" }, pane = panes[1], operation = "orphans:p1:0:" .. since_ms,
    }
    assert(asked.body:find("2 of its helpers", 1, true), asked.body)
    t.finish(asked, "done")
    t.expect_no_intent()
    for _, pane in ipairs(panes) do t.update_pane(pane, { orphan = t.null }) end
  end
end)

t.case("the close names the rest episode that elapsed", function()
  local pane = helper(true)
  t.advance("10s")
  local asked = t.expect_intent{ intent = "close", with_parent = true, pane = pane }
  t.eq(asked.expect.rest, { number = 9 })
  t.eq(asked.expect.orphan, {
    number = 4, parent = "p1", parent_closing = 2, parent_label = "otter", kept = false,
  })
end)

t.case("only helpers still running are named after the settle", function()
  t.reach(true)
  local resting = helper(true)
  another_helper()
  t.advance("10s")
  local intents = t.intents()
  assert(#intents == 2, "one close and one notice")
  for _, intent in ipairs(intents) do
    if intent.intent == "post" then
      assert(intent.body:find("helper beech", 1, true))
      assert(not intent.body:find("maple", 1, true))
    else
      assert(intent.pane == resting.id)
    end
  end
end)
