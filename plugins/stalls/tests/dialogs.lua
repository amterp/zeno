local t = require("muster.test")

local function setup(options)
  t.config{ after = "2s", escalate_after = "8s", long_block_after = "20s" }
  local pane = t.pane(options or { callsign = "otter" })
  local group = t.group{ members = { pane.callsign, "director", "@human" } }
  t.state(pane, "blocked")
  return pane, group
end

local function held(pane, group, author, activity, prompt)
  t.holding(pane, group, {
    pane = pane, first = 4, authors = { author or "director" }, woken = true,
    prompt = prompt or "empty",
    pane_facts = { activity = activity or "blocked", state_since_ms = t.now_ms(), revision = 1 },
  })
end

local function poster(group, to)
  local posted = t.expect_intent{ intent = "post", group = group.group, to = { to or "director" } }
  t.finish(posted, "done")
end

local function person(pane)
  return t.expect_intent{ intent = "tell_person", about = pane }
end

t.case("a message held by a dialog escalates once with the block guard", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("2s")
  poster(group)
  t.advance("6s")
  local asked = person(pane)
  t.eq(asked.expect.holding.first, 4)
  t.eq(asked.expect.block, { since_ms = pane.block_since_ms or t.now_ms() - 8000 })
  assert(asked.operation:find("blocked:" .. pane.id .. ":", 1, true), asked.operation)
  t.finish(asked, "done")
  t.advance("2m")
  t.expect_no_intent()
end)

t.case("a stuck program that somebody can restart is not escalated", function()
  local pane, group = setup()
  t.state(pane, "stuck")
  held(pane, group, nil, "stuck")
  t.advance("2s")
  poster(group)
  t.advance("2m")
  t.expect_no_intent()
end)

t.case("a covered prompt can escalate with a holding guard alone", function()
  local pane, group = setup()
  t.state(pane, "idle")
  held(pane, group, nil, "idle", "covered")
  t.advance("2s")
  poster(group)
  t.advance("6s")
  local asked = person(pane)
  t.eq(asked.expect.block, nil)
  assert(not asked.operation:find("blocked:", 1, true), asked.operation)
  t.eq(asked.expect.holding.first, 4)
end)

t.case("a person who posted the message receives only the ordinary stall notice", function()
  local pane, group = setup()
  held(pane, group, "@human")
  t.advance("2s")
  poster(group, "@human")
  t.advance("2m")
  t.expect_no_intent()
end)

t.case("a dialog waits until the person is reachable", function()
  local pane, group = setup()
  held(pane, group)
  t.reach(false)
  t.advance("2s")
  poster(group)
  t.advance("30s")
  t.expect_no_intent()
  t.reach(true)
  person(pane)
end)

t.case("an old block stops waiting for the person when it is answered", function()
  local pane = setup()
  t.advance("19s")
  t.state(pane, "idle")
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("an old dialog without an unread is noticed once and a later dialog anew", function()
  local pane = setup()
  t.advance("19999ms")
  t.expect_no_intent()
  t.advance("1ms")
  local first = person(pane)
  t.eq(first.unless, { "holding" })
  assert(first.body:find("otter (" .. pane.id .. ") has been at a dialog", 1, true))
  assert(first.body:find("--pane otter", 1, true))
  t.finish(first, "done")
  t.advance("20s")
  t.expect_no_intent()
  t.state(pane, "idle")
  t.state(pane, "blocked")
  t.advance("20s")
  local second = person(pane)
  assert(first.operation ~= second.operation)
  assert(first.expect.block.since_ms ~= second.expect.block.since_ms)
end)

for _, field in ipairs{ "quiet", "helper" } do
  t.case("the long block watch leaves a " .. field .. " pane alone", function()
    local maker = t.pane{ id = "maker" }
    setup{ callsign = "otter", maker = field == "helper" and maker or nil, quiet = field == "quiet" }
    t.advance("2m")
    t.expect_no_intent()
  end)
end

t.case("a dialog carries its elapsed time across handoff", function()
  local pane = setup()
  t.advance("19s")
  t.handoff()
  t.advance("1s")
  person(pane)
end)

t.case("a dialog the person was told of is not told again after handoff", function()
  local pane, group = setup()
  held(pane, group)
  t.advance("2s")
  poster(group)
  t.advance("6s")
  t.finish(person(pane), "done")
  t.holding(pane, group, false)
  t.handoff()
  -- The long-block notice is the dialog's operation too, so the daemon answers it as done.
  t.advance("42s")
  t.expect_no_intent()
end)

t.case("scoped disable turns off the pane watch but leaves the group watch active", function()
  local pane, group = setup()
  t.pane_config(pane, { enabled = false })
  t.advance("30s")
  t.expect_no_intent()
  held(pane, group)
  t.advance("2s")
  poster(group)
  t.holding(pane, group, false)
  t.advance("30s")
  t.expect_no_intent()
end)

t.case("a scoped duration can shorten one pane's long block", function()
  local pane = setup()
  t.pane_config(pane, { long_block_after = "3s" })
  t.advance("2999ms")
  t.expect_no_intent()
  t.advance("1ms")
  person(pane)
end)
