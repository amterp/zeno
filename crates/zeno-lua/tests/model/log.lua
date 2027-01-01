local t = require("zeno.test")

local function check(what, got, want) t.eq(got, want, what) end

local function lines(from, to)
  local lines = {}
  for line = from, to do lines[#lines + 1] = "line " .. line .. (line % 7 == 0 and " ERROR" or "") .. "\n" end
  return table.concat(lines)
end

t.case("a program's output is followed until the person moves up", function()
  t.spawn_fixture{
    { stdout = lines(1, 20) },
    { at = "1s", stdout = lines(21, 30) },
    { at = "2s", stdout = lines(31, 40) },
    { at = "3s", exit_code = 3 },
  }
  local args = { command = { "kubectl", "logs", "-f", "web" } }
  local log = t.open_type(".log", { args = args, size = { cols = 40, rows = 8 } })
  local function place() return { t.view(log).fields.selected, t.view(log).fields.following } end
  local function foot()
    local rows = t.view(log).rows
    return rows[#rows]:match("^%S+ ?%d*")
  end
  t.advance("500ms")
  t.eq(t.view(log).failed, nil)
  t.eq(t.view(log).notice, nil)
  check("follows the end", place(), { 20, true })
  t.key(log, "k")
  t.advance("1s")
  check("stays put after moving up", place(), { 19, false })
  t.eq(foot(), "paused ")
  t.key(log, "G")
  t.advance("1s")
  check("G follows again", place(), { 40, true })
  t.call(log, "go_to", { line = 12 })
  check("go_to", place(), { 12, false })
  t.key(log, "/")
  t.type_text(log, "ERROR")
  check("a filter moves to a line that is shown", place()[1] % 7, 0)
  t.eq(t.rows(log)[1].parts[1].fg, "red")
  t.advance("1s")
  t.eq(foot(), "exited 3")
end)
