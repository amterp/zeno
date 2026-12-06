local t = require("muster.test")

local function helper(at_rest)
  local pane = t.pane{ callsign = "maple", harness = "codex" }
  local now_ms = t.now_ms()
  t.lifecycle(pane, {
    orphan = { number = 4, maker = "p1", maker_closing = 2, called = "otter", since_ms = now_ms },
    rest_since_ms = at_rest and now_ms or nil,
    rest = at_rest and { number = 9, since_ms = now_ms } or nil,
  })
  return pane
end

t.case("an orphan closes only after resting for the settle", function()
  t.reach(true)
  local pane = helper(true)
  t.advance("9s")
  t.expect_no_intent()
  t.advance("1s")
  t.expect_intent{
    intent = "close", with_maker = true, pane = pane, operation = "close:" .. pane.id .. ":4",
  }
end)

t.case("the person hears once about all the maker's helpers that are still running", function()
  t.reach(true)
  helper(false)
  local other = t.pane{ callsign = "beech", harness = "codex" }
  t.lifecycle(other, { orphan = { maker = "p1", called = "otter", since_ms = t.now_ms() } })
  t.advance("9s")
  t.expect_no_intent()
  t.advance("1s")
  local intents = t.intents()
  assert(#intents == 1 and intents[1].intent == "post")
  assert(intents[1].body:find("2 of its helpers", 1, true))
  assert(intents[1].body:find("beech, maple", 1, true))
  t.finish(intents[1], "done")
  t.advance("1m")
  t.expect_no_intent()
end)

t.case("an orphan starting work before its guarded close gets another settle", function()
  t.reach(false)
  local pane = helper(true)
  t.advance("10s")
  local asked = t.expect_intent{ intent = "close", with_maker = true, pane = pane }
  t.finish(asked, "refused", { guard = "rest" })
  t.lifecycle(pane, { rest_since_ms = t.now_ms() })
  t.advance("9s")
  t.expect_no_intent()
  t.advance("1s")
  t.expect_intent{ intent = "close", with_maker = true, pane = pane }
end)

t.case("an orphan notice is held while the person is out of reach", function()
  t.reach(false)
  helper(false)
  t.advance("15s")
  t.expect_no_intent()
  t.reach(true)
  local asked = t.expect_intent{ intent = "post", to = { "@human" }, pane = "p1" }
  assert(asked.operation:find("orphan:p1:", 1, true), asked.operation)
end)

t.case("the close names the rest episode that elapsed", function()
  local pane = helper(true)
  t.advance("10s")
  local asked = t.expect_intent{ intent = "close", with_maker = true, pane = pane }
  t.eq(asked.expect.rest, { number = 9 })
  t.eq(asked.expect.orphan, { number = 4, maker = "p1", maker_closing = 2, kept = false })
end)

t.case("only helpers still running are named after the settle", function()
  t.reach(true)
  local resting = helper(true)
  local working = t.pane{ callsign = "beech", harness = "codex" }
  t.lifecycle(working, { orphan = { maker = "p1", called = "otter", since_ms = t.now_ms() } })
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
