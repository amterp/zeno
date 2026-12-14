local t = require("muster.test")

local function started(argv, pane)
  local ran = t.run_command(argv, { pane = pane, cwd = "/work" })
  assert(ran.waits, ran.stderr)
  local resumed = t.resumed()
  t.eq(resumed.exit, 0, resumed.stderr)
  assert(resumed.stdout:find("w_1", 1, true), resumed.stdout)
end

t.case("once stops at the first matching batch and posts once", function()
  local owner = t.pane{ callsign = "owner" }
  t.spawn_fixture{
    { stdout = "skip\nPASS first\n" },
    { at = "1s", stdout = "PASS second\n" },
    { at = "2s", exit_code = 0 },
  }
  started("watch add --cmd checker --match ^PASS --once", owner)
  t.advance("500ms")
  local wake = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(wake.body:find("PASS first", 1, true), wake.body)
  assert(not wake.body:find("skip", 1, true), wake.body)
  t.advance("5s")
  t.expect_no_intent()
  t.eq(t.run_command("watch show w_1 --json").json.state, "done")
end)

t.case("streams wait for the read and throttle before sending buffered lines", function()
  local owner = t.pane{ callsign = "owner" }
  local inbox = t.group{ members = { "owner" } }
  local other = t.group{ members = { "owner", "elsewhere" } }
  t.config{ stream_buffer_lines = 2, stream_max_bytes = 9 }
  t.spawn_fixture{
    { stdout = "first\n" },
    { at = "1s", stdout = "aa\nbb\nccc\ndddd\n" },
    { at = "12s", exit_code = 3 },
  }
  started("watch add --cmd checker --on-line", owner)
  t.advance("500ms")
  local first = t.expect_intent{ intent = "post", to = { owner.id } }
  local entry = t.post{
    group = inbox.group, author = "@muster", via_plugin = "watch", to = { "owner" }, body = first.body,
  }
  t.post{ group = inbox.group, author = "@muster", via_plugin = "stalls", to = { "owner" }, body = first.body }
  t.post{
    group = other.group, author = "@muster@remote", via_plugin = "watch", to = { "owner" },
    body = (first.body:gsub("%[[^%]]+%]", "[other-daemon]", 1)),
  }
  t.holding(owner, other, { first = 1, authors = { "elsewhere" } })
  t.finish(first, "done")
  t.advance("9s")
  t.expect_no_intent()
  t.read(owner, inbox, entry)

  local second = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(second.body:find("[+2 earlier matching lines dropped]\nccc\ndddd", 1, true), second.body)
  entry = t.post{
    group = inbox.group, author = "@muster", via_plugin = "watch", to = { "owner" }, body = second.body,
  }
  t.finish(second, "done")
  t.read(owner, inbox, entry)
  t.advance("4999ms")
  t.expect_no_intent()
  t.advance("1ms")
  local ended = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(ended.body:find("exited with status 3", 1, true), ended.body)
end)

t.case("streams recover the unread wake after its posted event is dropped", function()
  local owner = t.pane{ callsign = "owner" }
  local inbox = t.group{ members = { "owner" } }
  t.spawn_fixture{ { stdout = "one\n" }, { at = "2s", stdout = "two\n" } }
  started("watch add --cmd checker --on-line --throttle 0s", owner)
  t.advance("500ms")
  local first = t.expect_intent{ intent = "post", to = { owner.id } }
  t.finish(first, "done")
  t.drop_observations(1)
  local entry = t.post{
    group = inbox.group, author = "@muster", via_plugin = "watch", to = { "owner" }, body = first.body,
  }
  t.advance("3s")
  t.expect_no_intent()
  t.read(owner, inbox, entry)
  local second = t.expect_intent{ intent = "post", to = { owner.id } }
  assert(second.body:find("output #2", 1, true), second.body)
  assert(second.body:find("two", 1, true), second.body)
end)

t.case("stream slot refusal leaves no watch or decoration", function()
  local owner = t.pane{ callsign = "owner" }
  local ran = t.run_command("watch add --cmd checker --on-line", { pane = owner })
  t.eq(ran.exit, 1)
  assert(ran.stderr:find("could not start", 1, true), ran.stderr)
  t.eq(#t.run_command("watch list --json").json, 0)
  t.eq(#t.decorations(owner), 0)
end)
