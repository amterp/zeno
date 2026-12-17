local t = require("zeno.test")

local function setup(options)
  options = options or { callsign = "otter" }
  options.harness = "claude"
  return t.pane(options)
end

local function crash(pane, fields)
  local now_ms = t.now_ms()
  local crashed = {
    number = 1, since_ms = now_ms, exit_status = 139, signal = "SIGSEGV", report_path = "",
    report_pending = false, harness = "claude", resumes = true,
  }
  for key, value in pairs(fields or {}) do crashed[key] = value end
  t.update_pane(pane, { state = "crashed", harness = t.null, crash = crashed })
end

local function person(pane)
  return t.expect_intent{ intent = "post", to = { "@human" }, pane = pane, track_reply = true }
end

t.case("a crashed pane nobody made is told to the person once, after the settle", function()
  local pane = setup()
  crash(pane)
  t.advance("9s")
  t.expect_no_intent()
  t.advance("1s")
  local told = person(pane)
  assert(told.body:find("otter (" .. pane.id .. ") crashed 10s ago", 1, true), told.body)
  assert(told.body:find("SIGSEGV ended it (exit status 139)", 1, true), told.body)
  assert(not told.body:find("core dump", 1, true), told.body)
  assert(told.expect.state == "crashed", "the notice is guarded by the pane still being crashed")
  assert(told.body:find("`zeno pane restart --pane otter`, resumes its session", 1, true), told.body)
  t.finish(told, "done")
  t.advance("1h")
  t.expect_no_intent()
end)

t.case("a later crash is told anew", function()
  local pane = setup()
  crash(pane)
  t.advance("10s")
  local first = person(pane)
  t.finish(first, "done")
  t.update_pane(pane, { state = "idle", harness = "claude", crash = t.null })
  crash(pane, { number = 2 })
  t.advance("10s")
  local second = person(pane)
  assert(first.operation ~= second.operation)
end)

t.case("the notice waits for the crash report and names it", function()
  local pane = setup()
  local since_ms = t.now_ms()
  crash(pane, { report_pending = true })
  t.advance("30s")
  t.expect_no_intent()
  crash(pane, {
    since_ms = since_ms, report_path = "/Users/x/Library/Logs/DiagnosticReports/claude-1.ips",
  })
  t.advance("3s")
  local told = person(pane)
  local named = "macOS wrote a crash report: /Users/x/Library/Logs/DiagnosticReports/claude-1.ips."
  assert(told.body:find(named, 1, true), told.body)
end)

t.case("a Linux core dump is named in the crash notice", function()
  local pane = setup()
  local dump = "/var/lib/systemd/coredump/core.claude.1000.boot.123.456.zst"
  crash(pane, { report_path = dump })
  t.advance("10s")
  local told = person(pane)
  assert(told.body:find("Linux saved a core dump: " .. dump .. ".", 1, true), told.body)
end)

t.case("an exit of the agent's own that left no session says so", function()
  local pane = setup()
  crash(pane, { exit_status = 3, signal = "", resumes = false })
  t.advance("10s")
  local told = person(pane)
  assert(told.body:find("it exited with status 3", 1, true), told.body)
  assert(told.body:find("nothing can resume it", 1, true), told.body)
end)

for _, field in ipairs{ "quiet", "helper" } do
  t.case("the crash watch leaves a " .. field .. " pane alone", function()
    local parent = t.pane{ id = "parent" }
    local pane = setup{
      callsign = "otter", parent = field == "helper" and parent or nil, quiet = field == "quiet",
    }
    crash(pane)
    t.advance("1h")
    t.expect_no_intent()
  end)
end

t.case("a pane somebody typed into before the settle is not told", function()
  local pane = setup()
  crash(pane)
  t.advance("5s")
  t.update_pane(pane, { state = "unknown", crash = t.null })
  t.advance("1h")
  t.expect_no_intent()
end)

t.case("notify_crash turns the notice off", function()
  local pane = setup()
  t.config{ notify_crash = false }
  crash(pane)
  t.advance("1h")
  t.expect_no_intent()
end)

t.case("a person out of reach is told once back in reach", function()
  local pane = setup()
  t.reach(false)
  crash(pane)
  t.advance("30m")
  t.expect_no_intent()
  t.reach(true)
  person(pane)
end)

t.case("a crash notice offers a restart that resumes the session when picked", function()
  local pane = setup()
  crash(pane)
  t.advance("10s")
  local told = person(pane)
  assert(told.options[1] == "Restart it", "the notice offers no restart")
  assert(told.body:find("`zeno pane restart --pane otter`", 1, true), told.body)
  t.finish(told, "done")
  t.answer_post(told.operation, { answer = "Restart it" })
  local restart = t.expect_intent{ intent = "restart", pane = pane }
  assert(restart.expect.state == "crashed", "the restart is guarded by the pane still being crashed")
end)

t.case("a crash notice answered in words or not at all restarts nothing", function()
  local pane = setup()
  crash(pane)
  t.advance("10s")
  local told = person(pane)
  t.finish(told, "done")
  t.answer_post(told.operation, { reply = "leave it, I'll look later" })
  t.advance("1h")
  t.expect_no_intent()
end)

t.case("a restart picked after the pane came back restarts nothing", function()
  local pane = setup()
  crash(pane)
  t.advance("10s")
  local told = person(pane)
  t.finish(told, "done")
  t.update_pane(pane, { state = "idle", harness = "claude", crash = t.null })
  t.answer_post(told.operation, { answer = "Restart it" })
  t.expect_no_intent()
end)

t.case("a crash with no session to resume offers no restart", function()
  local pane = setup()
  crash(pane, { exit_status = 3, signal = "", resumes = false })
  t.advance("10s")
  local told = person(pane)
  assert(#(told.options or {}) == 0, "offered a restart with nothing to resume")
end)
