local t = require("zeno.test")

t.case("pane conditions match simultaneously, including a linked pane", function()
  local owner = t.pane{ callsign = "owner" }
  local near = t.pane{ callsign = "near" }
  local far = t.pane{ callsign = "far", machine = "devenv", owned = false }
  t.state(near, "working")
  t.state(far, "working")

  local ran = t.run_command("watch add --pane near --pane far@devenv --until idle,blocked", { pane = owner })
  t.eq(ran.exit, 0, ran.stderr)
  t.eq(t.decorations(owner)[1].text, "Watch")
  t.state(near, "done")
  t.state(near, "working")
  t.state(far, "blocked")
  t.advance("1h")
  t.expect_no_intent()
  t.state(near, "done")
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(wake.body:find("matched near, far until idle,blocked", 1, true), wake.body)
  t.eq(t.run_command("watch show w_1 --json").json.state, "done")
  t.eq(#t.decorations(owner), 0)
end)

t.case("temporary owner closure keeps its watch and permanent closure cancels it", function()
  local owner = t.pane{ callsign = "owner" }
  local target = t.pane{ callsign = "target" }
  t.state(target, "working")
  t.eq(t.run_command("watch add --pane target --until idle", { pane = owner }).exit, 0)
  t.close(owner)
  t.eq(t.run_command("watch show w_1 --json").json.state, "armed")

  owner = t.pane{ id = owner.id, callsign = "owner" }
  t.eq(t.decorations(owner)[1].text, "Watch")
  t.close(owner)
  t.forget(owner)
  t.eq(t.run_command("watch show w_1").exit, 1)
  t.state(target, "idle")
  t.expect_no_intent()
end)

t.case("caps name their occupants and cancel updates the badge", function()
  local owner = t.pane{ callsign = "owner" }
  local target = t.pane{ callsign = "target" }
  t.state(target, "working")
  t.config{ max_per_pane = 2, max_total = 3 }
  local args = "watch add --pane target --until idle"
  t.eq(t.run_command(args, { pane = owner }).exit, 0)
  t.eq(t.run_command(args, { pane = owner }).exit, 0)
  t.eq(t.decorations(owner)[1].text, "Watch 2")
  local refused = t.run_command(args, { pane = owner })
  t.eq(refused.exit, 1)
  assert(refused.stderr:find("w_1, w_2", 1, true), refused.stderr)
  t.eq(#t.run_command("watch list --pane owner --json").json, 2)
  t.eq(t.run_command("watch cancel w_1").exit, 0)
  t.eq(t.decorations(owner)[1].text, "Watch")
  t.eq(t.run_command("watch cancel --pane owner").exit, 0)
  t.eq(#t.decorations(owner), 0)
end)

t.case("a question of a pane's type counts as blocked whatever its agent does", function()
  local owner = t.pane{ callsign = "owner" }
  local target = t.pane{ callsign = "target", harness = "codex" }
  t.state(target, "working")
  t.eq(t.run_command("watch add --pane target --until blocked", { pane = owner }).exit, 0)
  t.expect_no_intent()
  t.update_pane(target, { asks = { type = "files.browser", title = "Delete it?", since_ms = 1 } })
  t.expect_intent{ intent = "post", to = { owner.id } }
end)
