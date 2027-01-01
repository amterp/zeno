local t = require("zeno.test")

local ONE = "diff --git a/one.txt b/one.txt\n@@ -1 +1 @@\n-line\n+line one\n"

local function open()
  return t.open_type(".files", { args = { repo = { daemon = "devenv", path = "/src/app" } } })
end

local function asked(from)
  local lines = {}
  for i, request in ipairs(t.exec_requests()) do
    if i >= (from or 1) then lines[#lines + 1] = table.concat(request.argv, " ") end
  end
  return lines
end

t.case("it selects the first file and loads its diff, on the machine of the repository", function()
  t.exec_fixture{ stdout = "one.txt\0two.txt\0" }
  t.exec_fixture{ stdout = ONE }
  local pane = open()
  t.eq(t.view(pane).title, "diff app")
  t.eq(t.view(pane).fields.selected, "one.txt")
  t.eq(asked(), { "git diff --name-only -z", "git diff -- one.txt" })
  t.eq(t.exec_requests()[2].cwd.daemon, "devenv")
end)

t.case("s stages the file, says so once git has, and looks again", function()
  t.exec_fixture{ stdout = "one.txt\0two.txt\0" }
  t.exec_fixture{ stdout = ONE }
  local pane = open()
  t.exec_fixture{ at = "2s" }
  t.exec_fixture{ stdout = "two.txt\0" }
  t.exec_fixture{ stdout = "" }
  t.key(pane, "s")
  t.eq(t.view(pane).events, {})
  t.advance("2s")
  t.eq(t.view(pane).events, { { name = "staged", value = { path = "one.txt" } } })
  t.eq(t.view(pane).fields.selected, "two.txt")
  t.eq(asked(3), { "git add -- one.txt", "git diff --name-only -z", "git diff -- two.txt" })
end)

t.case("what git says when it fails is said in the pane", function()
  t.exec_fixture{ exit_code = 128, stderr = "fatal: not a git repository\n" }
  local pane = open()
  t.eq(t.view(pane).notice, "git: fatal: not a git repository")
end)

t.case("j shows the diff of the next file, and Tab gives its lines the keys", function()
  t.exec_fixture{ stdout = "one.txt\0two.txt\0" }
  t.exec_fixture{ stdout = ONE }
  local pane = open()
  t.exec_fixture{ stdout = (ONE:gsub("one", "two")) }
  t.key(pane, "j")
  t.eq(t.view(pane).fields.selected, "two.txt")
  t.key(pane, "tab")
  t.key(pane, "j")
  t.eq(t.view(pane).fields.line, 2)
end)
