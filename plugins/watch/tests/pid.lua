local t = require("muster.test")

local function watch()
  return t.run_command("watch show w_1 --json").json
end

t.case("an exit watch keeps the same process identity across handoff", function()
  local owner = t.pane{ callsign = "owner" }
  t.pid_fixture(123, 42, "8s")
  local ran = t.run_command("watch add --pid 123", { pane = owner })
  t.eq(ran.exit, 0, ran.stderr)
  t.eq(watch().details.start_time_ns, 42)
  t.advance("3s")
  t.handoff()
  t.eq(watch().state, "armed")
  t.advance("4999ms")
  t.expect_no_intent()
  t.advance("1ms")
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  t.eq(wake.body, "watch w_1 matched PID 123 exit")
  t.eq(watch().state, "done")
end)

t.case("a process already gone satisfies a PID watch", function()
  local owner = t.pane{ callsign = "owner" }
  local ran = t.run_command("watch add --pid 123", { pane = owner })
  t.eq(ran.exit, 0, ran.stderr)
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  t.eq(wake.body, "watch w_1 matched PID 123 exit")
  t.eq(watch().state, "done")
end)

t.case("a reused PID fails the watch after handoff", function()
  local owner = t.pane{ callsign = "owner" }
  t.pid_fixture(123, 42)
  t.eq(t.run_command("watch add --pid 123", { pane = owner }).exit, 0)
  t.pid_fixture(123, 43)
  t.handoff()
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  t.eq(wake.body, "watch w_1 failed: PID 123 exit (pid_reused)")
  t.eq(watch().state, "failed")
  t.eq(watch().details.start_time_ns, 42)
end)

t.case("an exit after cancellation does not wake the owner", function()
  local owner = t.pane{ callsign = "owner" }
  t.pid_fixture(123, 42, "3s")
  t.eq(t.run_command("watch add --pid 123", { pane = owner }).exit, 0)
  t.eq(t.run_command("watch cancel w_1").exit, 0)
  t.advance("3s")
  t.expect_no_intent()
  t.eq(#t.decorations(owner), 0)
end)
