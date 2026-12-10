local t = require("muster.test")

local function setup(options)
  t.config{ long_wait_after = "20m" }
  options = options or { callsign = "otter" }
  options.harness = "claude"
  return t.pane(options)
end

local function declare(pane, fields)
  local now_ms = t.now_ms()
  local wait = { number = now_ms, since_ms = now_ms, source = "declared", reason = "the subagents" }
  for key, value in pairs(fields or {}) do wait[key] = value end
  t.update_pane(pane, { state = "waiting", wait = wait })
  return wait
end

local function person(pane)
  return t.expect_intent{ intent = "post", to = { "@human" }, pane = pane }
end

t.case("a pane nobody made that waits past the threshold is told to the person once", function()
  local pane = setup()
  declare(pane)
  t.advance("1199999ms")
  t.expect_no_intent()
  t.advance("1ms")
  local told = person(pane)
  assert(told.body:find("otter (" .. pane.id .. ") has been waiting on the subagents for 20 minutes", 1, true), told.body)
  assert(told.body:find("gave the wait no deadline", 1, true), told.body)
  assert(told.body:find("muster pane read --pane otter --turn", 1, true), told.body)
  assert(told.expect.wait ~= nil, "the notice is guarded by the wait it is about")
  t.finish(told, "done")
  t.advance("1h")
  t.expect_no_intent()
end)

t.case("a later wait is told anew", function()
  local pane = setup()
  declare(pane)
  t.advance("20m")
  local first = person(pane)
  t.finish(first, "done")
  t.update_pane(pane, { state = "working", wait = t.null })
  t.advance("1m")
  declare(pane)
  t.advance("20m")
  local second = person(pane)
  assert(first.operation ~= second.operation)
end)

t.case("a wait that ends before the threshold is not told", function()
  local pane = setup()
  declare(pane)
  t.advance("19m")
  t.update_pane(pane, { state = "idle", wait = t.null })
  t.advance("1h")
  t.expect_no_intent()
end)

t.case("the notice says when a deadline will end the wait", function()
  local pane = setup()
  declare(pane, { deadline_ms = t.now_ms() + 30 * 60 * 1000 })
  t.advance("20m")
  local told = person(pane)
  assert(told.body:find("wakes it in 10 minutes, at the deadline it gave", 1, true), told.body)
end)

t.case("the notice says what ends a wait on a message", function()
  local pane = setup()
  declare(pane, { ends_on = "message" })
  t.advance("20m")
  local told = person(pane)
  assert(told.body:find("ends when the message it waits for arrives", 1, true), told.body)
end)

for _, field in ipairs{ "quiet", "helper" } do
  t.case("the long wait watch leaves a " .. field .. " pane alone", function()
    local parent = t.pane{ id = "parent" }
    local pane = setup{
      callsign = "otter", parent = field == "helper" and parent or nil, quiet = field == "quiet",
    }
    declare(pane)
    t.advance("2h")
    t.expect_no_intent()
  end)
end

t.case("a wait the screen shows or one that ran out is not told", function()
  local pane = setup()
  declare(pane, { source = "screen" })
  t.advance("2h")
  t.expect_no_intent()
  declare(pane, { ran_out = true })
  t.advance("2h")
  t.expect_no_intent()
end)

t.case("notify_long_wait turns the notice off", function()
  local pane = setup()
  t.config{ long_wait_after = "20m", notify_long_wait = false }
  declare(pane)
  t.advance("2h")
  t.expect_no_intent()
end)

t.case("a person out of reach is told once back in reach", function()
  local pane = setup()
  t.reach(false)
  declare(pane)
  t.advance("30m")
  t.expect_no_intent()
  t.reach(true)
  person(pane)
end)

t.case("a wait at its deadline is Muster's to end, and is not told", function()
  local pane = setup()
  declare(pane, { deadline_ms = t.now_ms() + 20 * 60 * 1000 })
  t.advance("20m")
  t.expect_no_intent()
end)
