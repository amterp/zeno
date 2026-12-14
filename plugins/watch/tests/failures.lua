local t = require("muster.test")

local function add(owner, argv)
  local ran = t.run_command("watch add " .. argv, { pane = owner })
  t.eq(ran.exit, 0, ran.stderr)
  return ran.stdout:match("^w_%d+")
end

local function watch(id)
  return t.run_command("watch show " .. id .. " --json").json
end

t.case("a watched pane can reopen before it is permanently forgotten", function()
  local owner = t.pane{ callsign = "owner" }
  local target = t.pane{ callsign = "target" }
  t.state(target, "working")
  local id = add(owner, "--pane target --until idle")
  t.close(target)
  t.eq(watch(id).state, "armed")
  target = t.pane{ id = target.id, callsign = "target" }
  t.state(target, "working")
  t.expect_no_intent()

  t.close(target)
  t.forget(target)
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(wake.body:find("failed: watched pane target closed permanently", 1, true), wake.body)
  t.eq(watch(id).state, "failed")
end)

t.case("fail-on-close wakes before a watched pane can reopen", function()
  local owner = t.pane{ callsign = "owner" }
  local target = t.pane{ callsign = "target" }
  local id = add(owner, "--pane target --until idle --fail-on-close")
  t.close(target)
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(wake.body:find("failed: watched pane target closed", 1, true), wake.body)
  t.eq(watch(id).state, "failed")
  t.forget(target)
  t.expect_no_intent()
end)

t.case("a returning link clears its timer and a live setting can end the next outage", function()
  local owner = t.pane{ callsign = "owner" }
  local far = t.pane{ callsign = "target", machine = "devenv", owned = false }
  t.state(far, "working")
  local id = add(owner, "--pane target@devenv --until idle")
  t.link("devenv", false)
  assert(watch(id).unreachable_since_ms[far.id])
  t.advance("4m")
  t.link("devenv", true)
  t.eq(watch(id).unreachable_since_ms, nil)
  t.expect_no_intent()

  t.config{ unreachable_fail_after = "0s" }
  t.link("devenv", false)
  t.advance("2h")
  t.eq(watch(id).state, "armed")
  t.config{ unreachable_fail_after = "5m" }
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(wake.body:find("failed: watched pane target is unreachable", 1, true), wake.body)
end)

t.case("a detached watch wakes its explicit target on timeout and stays listed for an hour", function()
  local owner = t.pane{ callsign = "owner" }
  t.pane{ callsign = "target" }
  local id = add(nil, "--pane target --until idle --timeout 2s --wake owner")
  t.advance("1999ms")
  t.expect_no_intent()
  t.advance("1ms")
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(wake.body:find("timed out after 2s", 1, true), wake.body)
  t.eq(watch(id).state, "timed_out")
  t.advance("1h")
  t.eq(t.run_command("watch show " .. id).exit, 1)
end)
