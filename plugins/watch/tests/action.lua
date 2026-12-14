local t = require("muster.test")

t.case("a detached trigger action keeps argv and cwd through handoff", function()
  local argv = { "/program", "--json", "two words", "", "--" }
  local ran = t.run_command({
    "watch", "add", "--file", "ready", "--forever", "--", table.unpack(argv),
  }, { cwd = "/work" })
  t.eq(ran.exit, 0, ran.stderr)
  local show = t.run_command("watch show w_1 --json").json
  t.eq(show.action_configured, true)
  t.eq(show.action, nil)
  t.eq(t.run_command("watch list --json").json[1].action, nil)
  local text = t.run_command("watch show w_1").stdout
  assert(text:find("action configured", 1, true), text)
  assert(not text:find("/program", 1, true), text)
  t.eq(#t.exec_requests(), 0)

  t.handoff()
  t.exec_fixture{ at = "10s" }
  t.file_fixture("/work/ready", "true")
  t.advance("2s")
  t.eq(t.exec_requests(), { {
    argv = argv, cwd = "/work", env = { MUSTER_WATCH_ID = "w_1", MUSTER_WATCH_EVENT = "matched" },
    timeout_ms = 300000,
  } })
  t.expect_no_intent()
  t.handoff()
  t.advance("10s")
  t.eq(#t.exec_requests(), 1)
  t.expect_no_intent()
end)

t.case("an action timeout reports the deadline even if exec killed the child", function()
  t.exec_fixture{ at = "5m", timed_out = true, signal = 9 }
  t.eq(t.run_command("watch add --pid 123 --forever -- program").exit, 0)
  t.advance("30s")
  t.expect_no_intent()
  t.advance("270s")
  local banner = t.expect_intent{ intent = "post", to = { "@human" } }
  t.eq(banner.body, "watch w_1 action timed out")
end)

t.case("an exec admission refusal raises a banner without retrying", function()
  t.eq(t.run_command("watch add --pid 123 --forever -- program").exit, 0)
  t.advance("0s")
  local banner = t.expect_intent{ intent = "post", to = { "@human" } }
  t.eq(banner.body, "watch w_1 action could not start")
  t.handoff()
  t.eq(#t.exec_requests(), 1)
  t.expect_no_intent()
end)

t.case("a failed trigger action sends a banner with the watch ID and exit status", function()
  local owner = t.pane{ callsign = "owner" }
  t.exec_fixture{ exit_code = 7, stderr = "private output" }
  local ran = t.run_command("watch add --pid 123 --wake owner --notify -- program private-argument", { pane = owner })
  t.eq(ran.exit, 0, ran.stderr)
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  local matched = t.expect_intent{ intent = "post", to = { "@human" }, operation = "w_1:banner:ended" }
  t.advance("0s")
  local failure = t.expect_intent{ intent = "post", to = { "@human" }, operation = "w_1:action:1:failed" }
  t.eq(wake.body, "watch w_1 matched PID 123 exit")
  t.eq(matched.body, wake.body)
  t.eq(failure.body, "watch w_1 action exited with status 7")
end)

t.case("a launch record that could not be saved prevents the exec", function()
  local ran = t.run_command("watch add --file /work/ready --forever -- program")
  t.eq(ran.exit, 0, ran.stderr)
  t.advance("1s")
  t.exec_fixture{}
  t.fail_saves(true)
  t.file_fixture("/work/ready", "true")
  t.advance("1s")
  t.eq(#t.exec_requests(), 0)
  t.fail_saves(false)
  t.handoff()
  t.eq(#t.exec_requests(), 0)
end)

t.case("a successful polling check can wait for a file before launching an action", function()
  t.exec_fixture{ exit_code = 3 }
  t.exec_fixture{}
  t.exec_fixture{}
  local ran = t.run_command("watch add --every 1s --cmd checker --file /work/ready --forever -- program")
  assert(ran.waits, ran.stderr)
  t.eq(t.resumed().exit, 0)
  t.advance("1s")
  local pending = t.run_command("watch show w_1 --json").json
  t.eq(pending.conditions[1].satisfied, false)
  t.eq(pending.conditions[2].satisfied, true)
  t.handoff()
  t.file_fixture("/work/ready", "true")
  t.advance("2s")
  local requests = t.exec_requests()
  t.eq(#requests, 3)
  t.eq(requests[3].argv, { "program" })
end)

t.case("a command-only stream keeps its final notice and expires after handoff", function()
  t.config{ max_total = 1 }
  t.spawn_fixture{ { stdout = "first\n" }, { at = "1s", exit_code = 0 } }
  t.exec_fixture{}
  local ran = t.run_command("watch add --cmd checker --on-line --forever -- program")
  assert(ran.waits, ran.stderr)
  t.eq(t.resumed().exit, 0)
  t.advance("1s")
  t.eq(t.exec_requests()[1].env.MUSTER_WATCH_EVENT, "output")
  t.expect_no_intent()
  t.handoff()
  t.advance("4500ms")
  local banner = t.expect_intent{ intent = "post", to = { "@human" } }
  t.eq(banner.body, "watch w_1 exited with status 0")
  t.eq(#t.exec_requests(), 1)
  t.advance("1h")
  t.eq(t.run_command("watch show w_1").exit, 1)
end)
