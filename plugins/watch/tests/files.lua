local t = require("muster.test")

local function state(id)
  return t.run_command("watch show " .. id .. " --json").json.state
end

t.case("relative paths use the caller's directory and keep their baseline on handoff", function()
  local owner = t.pane{ callsign = "owner", directory = "/pane" }
  t.file_fixture("/work/changed", "old")
  local ran = t.run_command("watch add --file ./new --file dir/../changed", { pane = owner, cwd = "/work" })
  t.eq(ran.exit, 0, ran.stderr)
  local details = t.run_command("watch show w_1 --json").json.details
  t.eq(details.files[1].path, "/work/new")
  t.eq(details.files[2].path, "/work/changed")

  t.file_fixture("/work/new", "ready")
  t.advance("2s")
  t.expect_no_intent()
  t.handoff()
  t.file_fixture("/work/changed", "new")
  t.advance("2s")
  t.expect_intent{ intent = "post", to = { owner.id } }
  t.eq(state("w_1"), "done")
end)

t.case("file watches share a polling tick and use a changed interval live", function()
  local owner = t.pane{ callsign = "owner", directory = "/pane" }
  t.eq(t.run_command("watch add --file first", { pane = owner }).exit, 0)
  t.advance("1s")
  t.eq(t.run_command("watch add --file second", { pane = owner }).exit, 0)
  t.file_fixture("/pane/first", "ready")
  t.file_fixture("/pane/second", "ready")
  t.advance("1s")
  t.eq(state("w_1"), "done")
  t.eq(state("w_2"), "done")

  t.advance("9s")
  t.eq(t.run_command("watch add --file third", { pane = owner }).exit, 0)
  t.config{ file_poll_interval_ms = 500 }
  t.file_fixture("/pane/third", "ready")
  t.advance("499ms")
  t.eq(state("w_3"), "armed")
  t.advance("1ms")
  t.eq(state("w_3"), "done")
end)

t.case("an uncheckable path fails and wakes the owner", function()
  local owner = t.pane{ callsign = "owner" }
  t.eq(t.run_command("watch add --file /work/blocked/new", { pane = owner }).exit, 0)
  t.file_fixture("/work/blocked", "regular file")
  t.advance("2s")
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  t.eq(wake.body, "watch w_1 failed: could not stat /work/blocked/new (io_error)")
  t.eq(state("w_1"), "failed")
end)
