local t = require("muster.test")

local function helper()
  local parent = t.pane{ id = "parent", callsign = "otter", in_reach = true }
  local pane = t.pane{ callsign = "maple", parent = parent, harness = "claude", state = "idle" }
  return pane, parent
end

local function crash(pane, fields)
  local now_ms = t.now_ms()
  local crashed = {
    number = 1, since_ms = now_ms, exit_status = 139, signal = "SIGSEGV", report_path = "",
    report_pending = false, harness = "claude", resumes = true,
  }
  for key, value in pairs(fields or {}) do crashed[key] = value end
  t.update_pane(pane, { state = "crashed", harness = t.null, rest = t.null, crash = crashed })
end

local function parent_notice(pane, parent)
  return t.expect_intent{ intent = "post", pane = pane, to = { parent.id } }
end

t.case("a crashed helper is told to its parent once, after the settle", function()
  local pane, parent = helper()
  crash(pane)
  t.advance("9s")
  t.expect_no_intent()
  t.advance("1s")
  local told = parent_notice(pane, parent)
  assert(told.body:find("maple (" .. pane.id .. ") crashed 10s ago", 1, true), told.body)
  assert(told.body:find("SIGSEGV ended it (exit status 139)", 1, true), told.body)
  assert(not told.body:find("core dump", 1, true), told.body)
  assert(told.body:find("`muster pane restart --pane maple` resumes its session", 1, true), told.body)
  t.finish(told, "done")
  t.advance("1h")
  t.expect_no_intent()
end)

t.case("a later crash is told anew", function()
  local pane, parent = helper()
  crash(pane)
  t.advance("10s")
  local first = parent_notice(pane, parent)
  t.finish(first, "done")
  t.update_pane(pane, { state = "idle", harness = "claude", crash = t.null })
  crash(pane, { number = 2 })
  t.advance("10s")
  local second = parent_notice(pane, parent)
  assert(first.operation ~= second.operation)
end)

t.case("the notice waits for the crash report and names it", function()
  local pane, parent = helper()
  local since_ms = t.now_ms()
  crash(pane, { report_pending = true })
  t.advance("30s")
  t.expect_no_intent()
  crash(pane, {
    since_ms = since_ms, report_path = "/Users/x/Library/Logs/DiagnosticReports/claude-1.ips",
  })
  t.advance("3s")
  local told = parent_notice(pane, parent)
  local named = "macOS wrote a crash report: /Users/x/Library/Logs/DiagnosticReports/claude-1.ips."
  assert(told.body:find(named, 1, true), told.body)
end)

t.case("a Linux core dump is named in the crash notice", function()
  local pane, parent = helper()
  local dump = "/var/lib/systemd/coredump/core.claude.1000.boot.123.456.zst"
  crash(pane, { report_path = dump })
  t.advance("10s")
  local told = parent_notice(pane, parent)
  assert(told.body:find("Linux saved a core dump: " .. dump .. ".", 1, true), told.body)
end)

t.case("an exit of the agent's own that left no session says so", function()
  local pane, parent = helper()
  crash(pane, { exit_status = 3, signal = "", resumes = false })
  t.advance("10s")
  local told = parent_notice(pane, parent)
  assert(told.body:find("it exited with status 3", 1, true), told.body)
  assert(told.body:find("nothing can resume it", 1, true), told.body)
  assert(not told.body:find("pane restart", 1, true), told.body)
end)

t.case("a crash that is over before the settle is not told", function()
  local pane = helper()
  crash(pane)
  t.advance("5s")
  t.update_pane(pane, { state = "idle", harness = "claude", crash = t.null })
  t.advance("1h")
  t.expect_no_intent()
end)

t.case("notify_crash turns the notice off", function()
  local pane = helper()
  t.config{ notify_crash = false }
  crash(pane)
  t.advance("1h")
  t.expect_no_intent()
end)
