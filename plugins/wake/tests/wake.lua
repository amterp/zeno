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
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id, text = "finish the build" }
  t.finish(wake.id, "done")
  t.advance("1ms")
  t.eq(#t.records(), 0)
  t.eq(#t.decorations(otter), 0)
end)

t.case("lists each pending wake with its prompt", function()
  local otter = agent()
  local wake = schedule(otter, "20m", "check the gate")
  local listed = t.run_command{ "wake", "list" }
  t.eq(listed.exit, 0)
  t.eq(listed.json.wakes[1].id, wake.id)
  t.eq(listed.json.wakes[1].prompt, "check the gate")
  assert(listed.stdout:find("  scheduled  check the gate", 1, true), listed.stdout)
end)

t.case("keeps timers across daemon and harness restarts", function()
  local otter = agent()
  local wake = schedule(otter, "2m", "continue after restart")
  t.advance("1m")
  t.restart()
  t.session(otter, "second", "new")
  t.handoff()
  t.advance("60001ms")
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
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
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
end)

t.case("retries a held line and keeps same-pane wakes in order", function()
  local otter = agent()
  local first = schedule(otter, "2s", "first")
  local second = schedule(otter, "2s", "second")
  t.advance("2001ms")
  t.expect_intent{ intent = "type", pane = otter, operation = first.id }
  t.finish(first.id, "refused", "pending")
  t.expect_no_intent()
  t.advance("30001ms")
  t.expect_intent{ intent = "type", pane = otter, operation = first.id }
  t.finish(first.id, "done")
  t.advance("31s")
  t.expect_intent{ intent = "type", pane = otter, operation = second.id }
end)

t.case("cancels a future wake and requests cancellation of a ready line", function()
  local otter = agent()
  local future = schedule(otter, "20m", "cancel before due")
  local due = schedule(otter, "1s", "cancel while waiting")
  local first = t.run_command{ "wake", "cancel", future.id }
  t.eq(first.exit, 0)
  t.advance("1001ms")
  t.expect_intent{ intent = "type", pane = otter, operation = due.id }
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
    intent = "type", pane = otter, operation = wake.id, expect = { session = "first" },
  }
  t.finish(wake.id, "refused", { guard = "session" })
  t.advance("1ms")
  t.expect_intent{ intent = "post", to = { "@human" }, pane = otter }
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
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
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
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
  t.restart()
  t.advance("2ms")
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
  t.finish(wake.id, "done")
  t.advance("1ms")
  t.eq(#t.records(), 0)
end)

t.case("an interrupted line starts a new operation for the same wake", function()
  local otter = agent()
  local wake = schedule(otter, "1s", "run at least once")
  t.advance("1001ms")
  local original = t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
  t.finish(original, "unknown", { reason = "interrupted" })
  local repeated = t.expect_intent{
    intent = "type", pane = otter, operation = wake.id, text = "run at least once",
  }
  assert(repeated.submission ~= original.submission)
  t.finish(repeated, "done")
  t.advance("1ms")
  t.expect_no_intent()
  t.eq(#t.records(), 0)
end)

t.case("a due wake gets time to arrive after a long daemon restart", function()
  local otter = agent()
  local wake = schedule(otter, "1s", "wake after downtime")
  t.advance("1001ms")
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
  t.restart("31m")
  t.advance("2ms")
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
  t.finish(wake.id, "done")
  t.advance("1ms")
  t.expect_no_intent()
  t.eq(#t.records(), 0)
end)

t.case("a due wake gets time to arrive after its pane was closed", function()
  local otter = agent()
  local wake = schedule(otter, "1s", "wake after reopen")
  t.advance("1001ms")
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
  t.close(otter)
  t.finish(wake.id, "gave_up", "no_pane")
  t.advance("31m")
  t.expect_no_intent()
  t.pane{
    id = otter.id, callsign = "otter", harness = "claude", session = "first", state = "idle",
    reopened_after = 1,
  }
  t.advance("2ms")
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
end)

t.case("a waiting wake retries a failed deadline save without spinning", function()
  local otter = agent()
  local wake = schedule(otter, "1s", "wait for a writable store")
  t.fail_saves(true)
  t.advance("1100ms")
  t.expect_no_intent()
  local failures = 0
  for _, logged in ipairs(t.logged()) do
    if logged.event == "plugin.store.write_failed" then failures = failures + 1 end
  end
  assert(failures > 0 and failures < 8, "failed saves in the first 100ms: " .. failures)
  t.fail_saves(false)
  t.advance("2s")
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
end)

t.case("an unanswered line at the deadline can have a fresh try", function()
  local otter = agent()
  local wake = schedule(otter, "1s", "retry if delivery is unknown")
  t.advance("1001ms")
  local original = t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
  t.advance("30m")
  t.expect_no_intent()
  t.advance("30s")
  local repeated = t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
  assert(repeated.submission ~= original.submission)
  t.finish(repeated, "done")
  t.advance("1ms")
  t.expect_no_intent()
end)

t.case("a line that finishes after its pane closes removes the wake", function()
  local otter = agent()
  local wake = schedule(otter, "1s", "deliver before close")
  t.advance("1001ms")
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
  t.close(otter)
  t.fail_saves(true)
  t.finish(wake.id, "done")
  t.advance("1s")
  t.eq(t.run_command{ "wake", "list" }.json.wakes[1].state, "closed")
  t.fail_saves(false)
  t.advance("2s")
  assert(t.run_command{ "wake", "list" }.stdout:find("No pending wakes.", 1, true))
  t.expect_no_intent()
end)

for _, order in ipairs{ "before", "after" } do
  t.case("an unanswered line typed late, " .. order .. " its pane closes, removes the wake", function()
    local otter = agent()
    local wake = schedule(otter, "1s", "delivered late")
    t.advance("1001ms")
    local line = t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
    t.advance("30m")
    if order == "before" then t.finish(line, "done") end
    t.close(otter)
    if order == "after" then
      t.eq(t.run_command{ "wake", "list" }.json.wakes[1].state, "closed")
      t.finish(line, "done")
    end
    t.advance("31s")
    assert(t.run_command{ "wake", "list" }.stdout:find("No pending wakes.", 1, true))
    t.expect_no_intent()
  end)
end

t.case("a reload waits for the queued line's ending", function()
  local otter = agent()
  local wake = schedule(otter, "1s", "keep the queued line")
  t.advance("1001ms")
  t.expect_intent{ intent = "type", pane = otter, operation = wake.id }
  t.reload()
  t.expect_no_intent()
  t.finish(wake.id, "done")
  t.advance("1ms")
  t.eq(#t.records(), 0)
  t.advance("30m")
  t.expect_no_intent()
end)
