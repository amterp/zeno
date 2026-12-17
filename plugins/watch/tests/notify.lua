local t = require("zeno.test")

t.case("notify replaces the default pane wake and works outside a pane", function()
  local owner = t.pane{ callsign = "owner" }
  for _, args in ipairs({
    { argv = "watch add --pid 123 --notify", pane = owner },
    { argv = "watch add --pid 123 --notify --forever" },
  }) do
    local ran = t.run_command(args.argv, { pane = args.pane })
    t.eq(ran.exit, 0, ran.stderr)
    local banner = t.expect_intent{ intent = "post", to = { "@human" }, track_reply = true }
    assert(banner.body:find("matched PID 123 exit", 1, true), banner.body)
    t.finish(banner, "done")
    t.expect_no_intent()
  end
end)

t.case("the explicit pane wake and timeout banner survive handoff without repeats", function()
  local owner = t.pane{ callsign = "owner" }
  t.pid_fixture(123, 42)
  local ran = t.run_command("watch add --pid 123 --timeout 2s --notify --wake owner", { pane = owner })
  t.eq(ran.exit, 0, ran.stderr)
  t.handoff()
  t.advance("2s")
  local wake = t.expect_intent{ intent = "post", to = { owner.id }, operation = "w_1:ended" }
  local banner = t.expect_intent{ intent = "post", to = { "@human" }, operation = "w_1:banner:ended" }
  t.eq(banner.body, "watch w_1 timed out after 2s")
  t.eq(wake.body, banner.body)
  t.finish(wake, "done")
  t.finish(banner, "done")
  t.handoff()
  t.expect_no_intent()
end)

t.case("a banner-only stream delivers buffered output without a pane wake", function()
  t.spawn_fixture{ { stdout = "first\n" }, { at = "1s", stdout = "second\n" }, { at = "12s", exit_code = 0 } }
  local ran = t.run_command("watch add --cmd checker --on-line --notify --forever")
  assert(ran.waits, ran.stderr)
  t.eq(t.resumed().exit, 0)
  t.advance("500ms")
  local first = t.expect_intent{ intent = "post", to = { "@human" } }
  assert(first.body:find("first", 1, true), first.body)
  t.advance("4999ms")
  t.expect_no_intent()
  t.advance("1ms")
  local second = t.expect_intent{ intent = "post", to = { "@human" } }
  assert(second.body:find("second", 1, true), second.body)
end)
