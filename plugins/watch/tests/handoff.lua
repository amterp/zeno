local t = require("muster.test")

t.case("pane watches and their deadlines survive a daemon handoff", function()
  local owner = t.pane{ callsign = "owner" }
  local target = t.pane{ callsign = "target" }
  local ran = t.run_command("watch add --pane target --until idle --timeout 50s", { pane = owner })
  t.eq(ran.exit, 0, ran.stderr)
  t.advance("20s")
  t.handoff()
  t.eq(t.decorations(owner)[1].text, "Watch")
  t.advance("29s")
  t.expect_no_intent()
  t.advance("1s")
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(wake.body:find("timed out after 50s", 1, true), wake.body)
  t.finish(wake, "done")
  t.handoff()
  t.expect_no_intent()
  t.eq(t.run_command("watch show w_1 --json").json.state, "timed_out")
  t.eq(#t.decorations(owner), 0)
  t.state(target, "idle")
  t.expect_no_intent()
end)

t.case("a handoff ends the stream and wakes its owner once", function()
  local owner = t.pane{ callsign = "owner" }
  t.spawn_fixture{ { at = "1h", exit_code = 0 } }
  local ran = t.run_command("watch add --cmd checker --on-line", { pane = owner })
  assert(ran.waits, ran.stderr)
  t.eq(t.resumed().exit, 0)
  t.handoff()
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  t.eq(wake.body, "watch w_1 stopped because daemon restarted")
  t.finish(wake, "done")
  t.handoff()
  t.expect_no_intent()
  t.eq(t.run_command("watch show w_1 --json").json.state, "done")
end)

t.case("a refused handoff reports the lost stream without restarting the daemon", function()
  local owner = t.pane{ callsign = "owner" }
  t.spawn_fixture{ { at = "1h", exit_code = 0 } }
  local ran = t.run_command("watch add --cmd checker --on-line", { pane = owner })
  assert(ran.waits, ran.stderr)
  t.eq(t.resumed().exit, 0)
  t.handoff_refused()
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  t.eq(wake.body, "watch w_1 stopped during daemon handoff")
end)

t.case("an unread stream wake holds the final handoff notice", function()
  local owner = t.pane{ callsign = "owner" }
  local inbox = t.group{ members = { "owner" } }
  t.spawn_fixture{ { stdout = "first\n" }, { at = "1h", exit_code = 0 } }
  local ran = t.run_command("watch add --cmd checker --on-line", { pane = owner })
  assert(ran.waits, ran.stderr)
  t.eq(t.resumed().exit, 0)
  t.advance("500ms")
  local first = t.expect_intent{ intent = "post", to = { owner.id } }
  local entry = t.post{
    group = inbox.group, author = "@muster", via_plugin = "watch", to = { "owner" }, body = first.body,
  }
  t.finish(first, "done")
  t.handoff()
  t.advance("61m")
  t.expect_no_intent()
  t.eq(t.run_command("watch show w_1 --json").json.state, "done")
  t.read(owner, inbox, entry)
  local stopped = t.expect_intent{ intent = "post", to = { owner.id } }
  t.eq(stopped.body, "watch w_1 stopped because daemon restarted")
end)
