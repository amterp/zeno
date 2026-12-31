local t = require("zeno.test")

local function helper(busy, remote)
  local parent = t.pane{
    id = "parent", callsign = "otter", owned = not remote,
    in_reach = busy ~= "busy" and busy ~= "unknown",
  }
  local pane = t.pane{ callsign = "maple", parent = parent, harness = "codex", state = "idle" }
  return pane, parent
end

local function state(pane, activity, fields)
  fields = fields or {}
  local now_ms = t.now_ms()
  fields.state = activity
  fields.block = fields.block or t.null
  fields.rest = activity == "idle" and { number = now_ms, since_ms = now_ms } or t.null
  fields.unread_input = fields.unread_input or t.null
  t.update_pane(pane, fields)
end

local function block(pane, at_ms)
  at_ms = at_ms or t.now_ms()
  state(pane, "blocked", { block = { number = at_ms, since_ms = at_ms } })
end

local function work(pane, number, by, first_work)
  local now_ms = t.now_ms()
  by = by or "typed"
  local episode = (by == "typed" or first_work)
    and { number = number, since_ms = now_ms, reported = false } or nil
  state(pane, "working", {
    turn = { number = number, since_ms = now_ms, by = by }, work = episode,
  })
end

local function declare(pane, reason, limit_ms)
  local now_ms = t.now_ms()
  state(pane, "waiting", {
    wait = { number = now_ms, since_ms = now_ms, source = "declared", reason = reason,
             ends_on = "message", limit_ms = limit_ms },
  })
  return now_ms
end

local function unread(pane)
  local now_ms = t.now_ms()
  state(pane, "stuck", {
    unread_input = { number = now_ms, since_ms = now_ms, program = "codex", bytes = 8, pid = 10 },
  })
end

local function parent_notice(pane, parent)
  local to = parent and { parent.id } or nil
  local asked = t.expect_intent{ intent = "post", pane = pane, to = to, unless = { "out_of_reach" } }
  assert(asked.operation:find("parent:" .. pane.id .. ":", 1, true), asked.operation)
  t.finish(asked, "done")
end

t.case("a block settles and is told once per dialog including one that ignores a key", function()
  local pane = helper()
  local blocked_at_ms = t.now_ms()
  block(pane, blocked_at_ms)
  t.advance("9s")
  t.expect_no_intent()
  t.advance("1s")
  parent_notice(pane)
  state(pane, "working")
  block(pane, blocked_at_ms)
  t.advance("10s")
  t.expect_no_intent()
  block(pane)
  t.advance("10s")
  parent_notice(pane)
end)

t.case("a question of the helper's type is told once, beside what its agent needs", function()
  local pane, parent = helper()
  local asked_at_ms = t.now_ms()
  local asks = { type = "files.browser", title = "Delete notes.md?", since_ms = asked_at_ms }
  t.update_pane(pane, { asks = asks })
  t.advance("10s")
  local told = t.expect_intent{ intent = "post", pane = pane, to = { parent.id } }
  assert(told.body:find("files.browser asks: Delete notes.md?", 1, true), told.body)
  t.finish(told, "done")
  t.advance("1h")
  t.expect_no_intent()

  block(pane)
  t.advance("10s")
  parent_notice(pane)
  t.update_pane(pane, { asks = t.null })
  t.expect_no_intent()
end)

t.case("a helper handed to another parent tells it a need its old parent was told", function()
  local pane, old = helper()
  local new = t.pane{ id = "heron", callsign = "heron", owned = true, in_reach = true }
  block(pane)
  t.advance("10s")
  parent_notice(pane, old)
  t.update_pane(pane, { parent = new })
  parent_notice(pane, new)
  t.advance("10s")
  t.expect_no_intent()
end)

t.case("a busy parent hears a helper once it can hear it", function()
  local pane = helper("busy")
  block(pane)
  t.advance("10s")
  t.expect_no_intent()
  t.busy("parent", "free")
  parent_notice(pane)
end)

t.case("a need that ended while the parent was busy is dropped", function()
  local pane = helper("busy")
  block(pane)
  t.advance("10s")
  state(pane, "idle")
  t.busy("parent", "free")
  t.advance("10s")
  t.expect_no_intent()
end)

t.case("a remote parent is asked only when a notice is due and retried if busy", function()
  local pane = helper("free", true)
  t.advance("1m")
  t.expect_no_intent()
  block(pane)
  t.advance("10s")
  local asked = t.expect_intent{ intent = "post", pane = pane }
  t.finish(asked, "refused", { guard = "out_of_reach" })
  t.advance("4s")
  t.expect_no_intent()
  t.advance("1s")
  parent_notice(pane)
end)

t.case("a stopped reader is reported on its own settle", function()
  local pane = helper()
  unread(pane)
  t.advance("10s")
  parent_notice(pane)
end)

t.case("an idle helper only reports a work stretch once", function()
  local pane = helper()
  work(pane, 1)
  state(pane, "idle")
  t.advance("10s")
  parent_notice(pane)
  work(pane, 2, "chore")
  state(pane, "idle")
  work(pane, 3, "message")
  state(pane, "idle")
  t.advance("10s")
  t.expect_no_intent()
  work(pane, 4)
  state(pane, "idle")
  t.advance("10s")
  parent_notice(pane)
end)

t.case("a chores turn is not new work even if its attribution arrives late", function()
  local pane = helper()
  work(pane, 1, "chore")
  state(pane, "idle")
  t.advance("10s")
  t.expect_no_intent()
  work(pane, 2)
  state(pane, "working", {
    turn = { number = 2, since_ms = t.now_ms(), by = "chore" }, work = t.null,
  })
  state(pane, "idle")
  t.advance("10s")
  t.expect_no_intent()
end)

t.case("its first work counts when nothing else asked for it", function()
  local pane = helper()
  work(pane, 1, "message", true)
  state(pane, "idle")
  t.advance("10s")
  parent_notice(pane)
end)

t.case("a post is a report whether it precedes a dialog or the work is first seen in a dialog", function()
  local pane = helper()
  work(pane, 1)
  local post_ms = t.now_ms()
  block(pane)
  state(pane, "idle", { work = { number = 1, since_ms = post_ms, reported = true } })
  t.advance("10s")
  t.expect_no_intent()
  block(pane)
  local in_dialog_ms = t.now_ms()
  t.advance("1s")
  work(pane, 2)
  state(pane, "idle", { work = { number = 2, since_ms = in_dialog_ms, reported = true } })
  t.advance("10s")
  t.expect_no_intent()
end)

t.case("a dialog answered at the idle prompt was no work", function()
  local pane = helper()
  block(pane)
  t.advance("1s")
  state(pane, "idle")
  t.advance("10s")
  t.expect_no_intent()
end)

t.case("a post counts when the work observation is processed late", function()
  local pane = helper()
  local work_since_ms = t.now_ms()
  t.advance("1s")
  t.advance("1s")
  state(pane, "working", {
    turn = { number = 1, since_ms = work_since_ms, by = "typed" },
    work = { number = 1, since_ms = work_since_ms, reported = true },
  })
  state(pane, "idle")
  t.advance("10s")
  t.expect_no_intent()
end)

t.case("a helper waiting on its own working helpers has reported", function()
  local pane = helper()
  local child = t.pane{ parent = pane, harness = "codex" }
  work(child, 1)
  work(pane, 1)
  state(pane, "idle")
  t.advance("10s")
  t.expect_no_intent()
end)

t.case("a declared wait is reported once per declaration through handoff", function()
  local pane = helper()
  declare(pane, "the full gate")
  t.advance("9m")
  t.expect_no_intent()
  t.advance("1m")
  parent_notice(pane)
  t.handoff()
  work(pane, 2, "message")
  state(pane, "waiting")
  t.advance("10m")
  t.expect_no_intent()
  declare(pane, "the full gate")
  t.advance("10m")
  parent_notice(pane)
end)

t.case("a helper woken from its declared wait is not reported while it works", function()
  local pane = helper()
  declare(pane, "the gate")
  t.advance("5m")
  work(pane, 2, "message")
  t.advance("45m")
  state(pane, "waiting")
  t.advance("9m")
  t.expect_no_intent()
  t.advance("1m")
  local asked = t.expect_intent{ intent = "post", pane = pane }
  assert(asked.body:find("had been waiting on the gate for 10 minutes", 1, true), asked.body)
end)

t.case("an expired wait explains an unreported turn", function()
  local pane = helper()
  work(pane, 1)
  local waiting_at_ms = declare(pane, "the test", 3000)
  t.advance("3s")
  state(pane, "idle", {
    wait = { number = waiting_at_ms, since_ms = waiting_at_ms, source = "declared",
             reason = "the test", limit_ms = 3000, ran_out = true },
  })
  t.advance("10s")
  local intents = t.intents()
  assert(#intents == 1 and intents[1].body:find("ran out after 3s with nothing ending it", 1, true))
end)

t.case("a dialog left for the person is told once even when the parent is busy", function()
  t.reach(true)
  local pane = helper("busy")
  block(pane)
  t.advance("29m")
  t.expect_no_intent()
  t.advance("1m")
  local asked = t.expect_intent{ intent = "post", to = { "@human" }, pane = pane }
  assert(asked.operation:find("person:" .. pane.id .. ":", 1, true), asked.operation)
  t.finish(asked, "done")
  t.handoff()
  t.advance("31m")
  t.expect_no_intent()
end)

t.case("a long helper name does not prevent either dialog notice", function()
  local pane = helper()
  t.update_pane(pane, { name = string.rep("x", 1100) })
  block(pane)
  t.advance("10s")
  local parent = t.expect_intent{ intent = "post", to = { "parent" }, pane = pane }
  assert(parent.body:find("--pane maple", 1, true), parent.body)
  t.finish(parent, "done")
  t.advance("1790s")
  local person = t.expect_intent{ intent = "post", to = { "@human" }, pane = pane }
  assert(person.body:find("has been at a dialog", 1, true), person.body)
end)

for need, begin in pairs{
  blocked = function(pane) block(pane) end,
  stuck = function(pane) unread(pane) end,
  waiting = function(pane) declare(pane, "the gate") end,
  unreported = function(pane)
    work(pane, 1)
    state(pane, "idle")
  end,
} do
  t.case("a " .. need .. " helper whose name has spaces is commanded by its callsign", function()
    local pane = helper()
    t.update_pane(pane, { name = "Fix the login page" })
    begin(pane)
    t.advance(need == "waiting" and "10m" or "10s")
    local asked = t.expect_intent{ intent = "post", to = { "parent" }, pane = pane }
    assert(asked.body:find("Fix the login page (" .. pane.id .. ")", 1, true), asked.body)
    assert(asked.body:find("--pane maple", 1, true), asked.body)
    assert(not asked.body:find("--pane Fix", 1, true), asked.body)
  end)
end

t.case("the person's notice gives the callsign of a helper whose name has spaces", function()
  t.reach(true)
  local pane = helper("busy")
  t.update_pane(pane, { name = "Fix the login page" })
  block(pane)
  t.advance("30m")
  local asked = t.expect_intent{ intent = "post", to = { "@human" }, pane = pane }
  assert(asked.body:find("Fix the login page (" .. pane.id .. ")", 1, true), asked.body)
  assert(asked.body:find("zeno pane show --pane maple`", 1, true), asked.body)
end)

t.case("the person hears neither an answered dialog nor a stuck helper", function()
  t.reach(true)
  local pane = helper("busy")
  block(pane)
  t.advance("20m")
  unread(pane)
  t.advance("1h")
  t.expect_no_intent()
end)

t.case("a blocked dialog retains its due time during a handoff", function()
  t.reach(true)
  local pane = helper("busy")
  block(pane)
  t.advance("20m")
  t.handoff()
  t.advance("10m")
  t.expect_intent{ intent = "post", to = { "@human" }, pane = pane }
end)

t.case("a completed parent notice survives handoff", function()
  local pane = helper()
  block(pane)
  t.advance("10s")
  parent_notice(pane)
  t.handoff()
  t.advance("20s")
  t.expect_no_intent()
end)

t.case("a notice a handoff cut off reuses its operation and the exact post", function()
  local pane = helper()
  block(pane)
  t.advance("10s")
  local before = t.intents()
  t.update_pane(pane, { name = "new name" })
  t.handoff()
  t.expect_no_intent()
  t.advance("5s")
  local after = t.intents()
  assert(#before == 1 and #after == 1)
  assert(before[1].operation == after[1].operation)
  assert(before[1].body == after[1].body)
end)

t.case("the same stuck episode keeps its identity through handoff", function()
  local pane = helper()
  unread(pane)
  t.advance("10s")
  parent_notice(pane)
  t.handoff()
  t.advance("10s")
  t.expect_no_intent()
end)

t.case("an unreported stretch keeps its identity through handoff", function()
  local pane = helper()
  work(pane, 1)
  state(pane, "idle")
  t.advance("10s")
  parent_notice(pane)
  t.handoff()
  t.advance("10s")
  t.expect_no_intent()
end)

t.case("a blocked dialog that ended before handoff is not escalated", function()
  t.reach(true)
  local pane = helper("busy")
  block(pane)
  t.advance("20m")
  state(pane, "idle")
  t.handoff()
  t.advance("20m")
  t.expect_no_intent()
end)

t.case("a held parent notice keeps the length of its original dialog", function()
  local pane = helper("busy")
  block(pane)
  t.advance("29s")
  t.busy("parent", "free")
  local intents = t.intents()
  assert(#intents == 1 and intents[1].body:find("for 29s", 1, true))
end)

t.case("an expired wait that already told its parent does not tell them again", function()
  local pane = helper()
  work(pane, 1)
  local waiting_at_ms = declare(pane, "gate", 600001)
  t.advance("10m")
  parent_notice(pane)
  t.advance("1ms")
  state(pane, "idle", {
    wait = { number = waiting_at_ms, since_ms = waiting_at_ms, source = "declared",
             reason = "gate", limit_ms = 600001, ran_out = true },
  })
  t.advance("10s")
  t.expect_no_intent()
end)

t.case("a queued parent notice carries the episode it observed", function()
  local pane = helper()
  local blocked_at_ms = t.now_ms()
  state(pane, "blocked", {
    block = { number = 5, since_ms = blocked_at_ms },
  })
  t.advance("10s")
  local asked = t.expect_intent{ intent = "post", pane = pane }
  t.eq(asked.expect.block, { number = 5 })
  t.eq(asked.expect.wait, false)
  state(pane, "idle")
  t.finish(asked, "refused", { guard = "block" })
  t.advance("1m")
  t.expect_no_intent()
end)

t.case("a pane's settled timing applies only to that pane", function()
  local pane = helper()
  t.pane_config(pane, { settle = "2s" })
  block(pane)
  t.advance("1s")
  t.expect_no_intent()
  t.advance("1s")
  parent_notice(pane)
end)

t.case("a quiet unreachable parent does not hold a person's dialog notice", function()
  local pane = helper("unknown")
  t.reach(false)
  block(pane)
  t.advance("30m")
  t.expect_no_intent()
  t.reach(true)
  t.expect_intent{ intent = "post", to = { "@human" }, pane = pane }
end)

t.case("a busy parent hears a long wait only while that wait still holds", function()
  local pane = helper("busy")
  declare(pane, "gate")
  t.advance("10m")
  t.expect_no_intent()
  state(pane, "idle", { wait = t.null })
  t.busy("parent", "free")
  t.expect_no_intent()
  t.busy("parent", "busy")
  declare(pane, "gate")
  t.advance("10m")
  t.expect_no_intent()
  t.busy("parent", "free")
  parent_notice(pane)
end)

t.case("a helper waiting on its own sub-agents is reported only once they have ended", function()
  local pane = helper()
  work(pane, 1)
  t.facts(pane, { subagents = 2 })
  state(pane, "idle")
  t.advance("599s")
  t.expect_no_intent()
  t.facts(pane, { subagents = 1 })
  t.advance("100ms")
  t.facts(pane, { subagents = 0 })
  t.advance("9s")
  t.expect_no_intent()
  t.advance("1s")
  local asked = t.expect_intent{ intent = "post", pane = pane }
  assert(asked.body:find("its turn may have ended on an error", 1, true), asked.body)
end)

t.case("a helper its last sub-agent wakes is not reported in the moment before its turn", function()
  local pane = helper()
  work(pane, 1)
  t.facts(pane, { subagents = 1 })
  state(pane, "idle")
  t.advance("1m")
  t.facts(pane, { subagents = 0 })
  t.advance("2s")
  state(pane, "working", { turn = { number = 2, since_ms = t.now_ms(), by = "unknown" } })
  t.advance("1m")
  t.expect_no_intent()
end)

t.case("a sub-agent ending while the helper's own helper works still starts the settle", function()
  local pane = helper()
  local child = t.pane{ parent = pane, harness = "codex" }
  work(child, 1)
  work(pane, 1)
  t.facts(pane, { subagents = 1 })
  state(pane, "idle")
  t.advance("1m")
  t.facts(pane, { subagents = 0 })
  t.advance("1s")
  state(child, "idle")
  t.advance("8s")
  t.expect_no_intent()
  t.advance("1s")
  t.expect_intent{ intent = "post", pane = pane }
end)

t.case("sub-agents still reported after the wait limit no longer hold the notice", function()
  local pane = helper()
  work(pane, 1)
  t.facts(pane, { subagents = 1 })
  state(pane, "idle")
  t.advance("599s")
  t.expect_no_intent()
  t.advance("1s")
  local asked = t.expect_intent{ intent = "post", pane = pane }
  assert(asked.body:find("its harness still reports 1 sub-agent running, 10 minutes after it went idle",
    1, true), asked.body)
end)

t.case("a helper its screen shows waiting on background tasks is not reported", function()
  local pane = helper()
  work(pane, 1)
  local now_ms = t.now_ms()
  state(pane, "waiting", {
    wait = { number = now_ms, since_ms = now_ms, source = "screen",
             reason = "its background tasks", limit_ms = 600000 },
  })
  t.advance("20m")
  t.expect_no_intent()
end)

t.case("a screen's wait that ran out is named as the screen's", function()
  local pane = helper()
  work(pane, 1)
  local now_ms = t.now_ms()
  state(pane, "waiting", {
    wait = { number = now_ms, since_ms = now_ms, source = "screen",
             reason = "its background tasks", limit_ms = 600000 },
  })
  t.advance("10m")
  state(pane, "idle", {
    wait = { number = now_ms, since_ms = now_ms, source = "screen",
             reason = "its background tasks", limit_ms = 600000, ran_out = true },
  })
  t.advance("10s")
  local asked = t.expect_intent{ intent = "post", pane = pane }
  assert(asked.body:find("the wait its screen showed on its background tasks ran out after 10 minutes",
    1, true), asked.body)
end)

local function declare_until(pane, reason, deadline_ms)
  local now_ms = t.now_ms()
  state(pane, "waiting", {
    wait = { number = now_ms, since_ms = now_ms, source = "declared", reason = reason,
             deadline_ms = deadline_ms },
  })
end

t.case("a helper waiting with a deadline is not reported before the deadline", function()
  local pane = helper()
  declare_until(pane, "the suite", t.now_ms() + 50 * 60 * 1000)
  t.advance("10m")
  t.expect_no_intent()
  t.advance("40m")
  t.expect_no_intent()
end)

t.case("a helper whose wait Zeno ends at its deadline is not reported to its parent", function()
  local pane = helper()
  declare_until(pane, "deploy", t.now_ms() + 10 * 60 * 1000)
  t.advance("10m")
  state(pane, "working", { wait = t.null })
  t.advance("10m")
  t.expect_no_intent()
end)

t.case("a helper still waiting past its deadline is reported once the settle has passed", function()
  local pane = helper()
  declare_until(pane, "soak", t.now_ms() + 50 * 60 * 1000)
  t.advance("50m")
  t.expect_no_intent()
  t.advance("10s")
  local asked = t.expect_intent{ intent = "post", pane = pane }
  assert(asked.body:find("had been waiting on soak for 50 minutes", 1, true), asked.body)
  assert(asked.body:find("It is 10s past the deadline it gave, and the wait still stands.",
    1, true), asked.body)
  t.finish(asked, "done")
  t.advance("1h")
  t.expect_no_intent()
end)
