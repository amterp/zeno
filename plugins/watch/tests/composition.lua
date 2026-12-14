local t = require("muster.test")

local function show()
  return t.run_command("watch show w_1 --json").json
end

t.case("PID exit and file appearance can happen in either order", function()
  for index, exit_after in ipairs({ "1s", "3s" }) do
    local owner = t.pane{ callsign = "owner" .. index }
    local pid, path = 123 + index, "/work/file" .. index
    t.pid_fixture(pid, 42, exit_after)
    local ran = t.run_command({ "watch", "add", "--pid", tostring(pid), "--file", path }, { pane = owner })
    t.eq(ran.exit, 0, ran.stderr)
    local id = ran.stdout:match("^w_%d+")
    t.advance("1s")
    t.expect_no_intent()
    local view = t.run_command("watch show " .. id .. " --json").json
    t.eq(view.conditions[1].satisfied, index == 1)
    t.eq(view.conditions[2].satisfied, false)

    t.file_fixture(path, "ready")
    t.advance("1s")
    if index == 2 then
      t.expect_no_intent()
      local pending = t.run_command("watch show " .. id).stdout
      assert(pending:find("pending  PID", 1, true), pending)
      assert(pending:find("satisfied  file", 1, true), pending)
      t.advance("1s")
    end
    t.expect_intent{ intent = "post", to = { owner.id } }
    t.eq(t.run_command("watch show " .. id .. " --json").json.state, "done")
  end
end)

t.case("a pane must be ready when the last file condition matches", function()
  local owner = t.pane{ callsign = "owner" }
  local other = t.pane{ callsign = "other" }
  t.state(other, "idle")
  local ran = t.run_command("watch add --pane other --until idle --file /work/ready", { pane = owner })
  t.eq(ran.exit, 0, ran.stderr)
  t.eq(show().conditions[1].satisfied, true)
  t.state(other, "working")
  t.file_fixture("/work/ready", "ready")
  t.advance("2s")
  t.eq(show().conditions[1].satisfied, false)
  t.eq(show().conditions[2].satisfied, true)
  t.expect_no_intent()

  t.handoff()
  t.file_fixture("/work/ready")
  t.state(other, "idle")
  t.expect_intent{ intent = "post", to = { owner.id } }
  t.eq(show().state, "done")
end)

t.case("a one-shot command match survives after its pipe closes", function()
  local owner = t.pane{ callsign = "owner" }
  t.spawn_fixture{ { stdout = "ready\n" }, { at = "1s", exit_code = 0 } }
  local ran = t.run_command("watch add --cmd checker --once --file /work/ready", { pane = owner })
  assert(ran.waits, ran.stderr)
  t.eq(t.resumed().exit, 0)
  t.advance("1s")
  t.expect_no_intent()
  t.eq(show().conditions[2].satisfied, true)
  t.handoff()
  t.file_fixture("/work/ready", "ready")
  t.advance("2s")
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(wake.body:find("\nready", 1, true), wake.body)
  t.eq(show().state, "done")
end)

t.case("a composed command that exits before matching fails the watch", function()
  local owner = t.pane{ callsign = "owner" }
  t.spawn_fixture{ { exit_code = 1 } }
  local ran = t.run_command("watch add --cmd checker --match ready --once --file /work/ready", { pane = owner })
  assert(ran.waits, ran.stderr)
  t.eq(t.resumed().exit, 0)
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(wake.body:find("exited with status 1 before matching", 1, true), wake.body)
  t.eq(show().state, "failed")
end)
