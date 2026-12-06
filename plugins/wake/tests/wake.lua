local t = require("muster.test")

local function agent()
  return t.pane{ callsign = "otter", harness = "claude", session = "first", state = "idle" }
end

local function schedule(pane, time, prompt, same_session)
  local argv = { "wake", "--in", time, "--prompt", prompt }
  if same_session then argv[#argv + 1] = "--same-session" end
  local reply = t.run_command(argv, { pane = pane })
  assert(reply.exit == 0, reply.stderr)
  return reply.json
end

t.case("publishes pending wakes and removes the record on delivery", function()
  local otter = agent()
  local wake = schedule(otter, "20m", "finish the build")
  t.eq(wake.due_at_ms, t.now_ms() + 20 * 60 * 1000)
  t.advance("1ms")
  t.eq(#t.decorations(otter), 1)
  local records = t.records()
  t.eq(#records, 1)
  t.eq(records[1].value, { count = 1, next_due_at_ms = wake.due_at_ms, state = "scheduled" })
  t.advance("1199999ms")
  t.expect_no_intent()
  t.advance("1ms")
  t.expect_intent{ intent = "type_when_ready", pane = otter, operation = wake.id, text = "finish the build" }
  t.finish(wake.id, "done")
  t.advance("1ms")
  t.eq(#t.records(), 0)
  t.eq(#t.decorations(otter), 0)
end)

t.case("keeps timers across daemon and harness restarts", function()
  local otter = agent()
  local wake = schedule(otter, "2m", "continue after restart")
  t.advance("1m")
  t.restart()
  t.session(otter, "second", "new")
  t.handoff()
  t.advance("60001ms")
  t.expect_intent{ intent = "type_when_ready", pane = otter, operation = wake.id }
  t.finish(wake.id, "done")
  t.restart()
  local next_wake = schedule(otter, "1m", "different id")
  assert(next_wake.id ~= wake.id)
end)

t.case("waits for a closed pane to come back", function()
  local otter = agent()
  local wake = schedule(otter, "10s", "wake on reopen")
  t.close(otter)
  t.advance("1m")
  t.expect_no_intent()
  t.pane{ id = otter.id, callsign = "otter", harness = "claude", session = "first", state = "idle" }
  t.advance("2ms")
  t.expect_intent{ intent = "type_when_ready", pane = otter, operation = wake.id }
end)

t.case("retries a held line and keeps same-pane wakes in order", function()
  local otter = agent()
  local first = schedule(otter, "2s", "first")
  local second = schedule(otter, "2s", "second")
  t.advance("2001ms")
  t.expect_intent{ intent = "type_when_ready", pane = otter, operation = first.id }
  t.finish(first.id, "refused", "pending")
  t.expect_no_intent()
  t.advance("30001ms")
  t.expect_intent{ intent = "type_when_ready", pane = otter, operation = first.id }
  t.finish(first.id, "done")
  t.advance("31s")
  t.expect_intent{ intent = "type_when_ready", pane = otter, operation = second.id }
end)

t.case("cancels a future wake and requests cancellation of a ready line", function()
  local otter = agent()
  local future = schedule(otter, "20m", "cancel before due")
  local due = schedule(otter, "1s", "cancel while waiting")
  local first = t.run_command{ "wake", "cancel", future.id }
  t.eq(first.exit, 0)
  t.advance("1001ms")
  t.expect_intent{ intent = "type_when_ready", pane = otter, operation = due.id }
  local second = t.run_command{ "wake", "cancel", due.id }
  t.eq(second.json.delivery_may_have_started, true)
  t.advance("1ms")
  t.expect_cancel(due.id)
  t.advance("1h")
  t.expect_no_intent()
end)

t.case("keeps the scheduled session guard", function()
  local otter = agent()
  local wake = schedule(otter, "2s", "only this session", true)
  t.session(otter, "second", "new")
  t.advance("2001ms")
  t.expect_intent{
    intent = "type_when_ready", pane = otter, operation = wake.id, expect = { session = "first" },
  }
  t.finish(wake.id, "refused", { guard = "session" })
  t.advance("1ms")
  t.expect_intent{ intent = "tell_person", about = otter }
end)

t.case("does not show or deliver a schedule that failed to save", function()
  local otter = agent()
  t.fail_saves(true)
  local reply = t.run_command({ "wake", "--in", "1s", "--prompt", "lost" }, { pane = otter })
  t.eq(reply.exit, 1)
  t.advance("2s")
  t.expect_no_intent()
  t.eq(#t.records(), 0)
  t.eq(#t.decorations(otter), 0)
end)

t.case("uses the daemon clock for an absolute time", function()
  local otter = agent()
  local reply = t.run_command({ "wake", "--at", "00:01", "--prompt", "absolute" }, { pane = otter })
  assert(reply.exit == 0, reply.stderr)
  t.eq(reply.json.due_at_ms, t.now_ms() + 60 * 1000)
  assert(reply.stdout:find("00:01:00 +00:00", 1, true), reply.stdout)
end)

t.case("refuses conflicting time flags and multiline prompts", function()
  local otter = agent()
  for _, words in ipairs({
    { "wake", "--in", "0s", "--prompt", "empty delay" },
    { "wake", "--in", "1s", "--at", "15:00", "--prompt", "both" },
    { "wake", "--in", "1s", "--prompt", "first\nsecond" },
  }) do
    t.eq(t.run_command(words, { pane = otter }).exit, 2)
  end
end)

t.case("a delivered wake is not retried while saving its completion fails", function()
  local otter = agent()
  local wake = schedule(otter, "1s", "deliver once")
  t.advance("1001ms")
  t.expect_intent{ intent = "type_when_ready", pane = otter, operation = wake.id }
  t.fail_saves(true)
  t.finish(wake.id, "done")
  t.advance("2s")
  t.expect_no_intent()
  t.fail_saves(false)
  t.advance("1h")
  t.expect_no_intent()
  t.eq(#t.records(), 0)
end)

t.case("a restart recovers a wake that was already waiting on a prompt", function()
  local otter = agent()
  local wake = schedule(otter, "1s", "resume queued delivery")
  t.advance("1001ms")
  t.expect_intent{ intent = "type_when_ready", pane = otter, operation = wake.id }
  t.restart()
  t.advance("2ms")
  t.expect_intent{ intent = "type_when_ready", pane = otter, operation = wake.id }
  t.finish(wake.id, "done")
  t.advance("1ms")
  t.eq(#t.records(), 0)
end)
