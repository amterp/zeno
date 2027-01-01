local t = require("zeno.test")

local function put(path, text)
  local file = { daemon = "devenv", path = path }
  t.file_fixture(file, text)
  return file
end

local function open()
  return t.open_type(".viewer", { args = { file = put("/work/a.txt", "first\nsecond\n") } })
end

t.case("show changes the file, and starts at the line it names", function()
  local pane = open()
  t.eq(t.view(pane).title, "a.txt")
  local other = put("/work/b.txt", ("line\n"):rep(500))
  t.eq(t.call(pane, "show", { file = other, line = 200 }).ended, "done")
  t.eq(t.view(pane).title, "b.txt")
  t.eq(t.view(pane).fields.top, 200)
end)

t.case("a restart keeps the file and the first line", function()
  local pane = open()
  local other = put("/work/b.txt", ("line\n"):rep(500))
  t.call(pane, "show", { file = other, line = 200 })
  t.restart()
  t.eq(t.view(pane).fields.file.path, "/work/b.txt")
  t.eq(t.view(pane).fields.top, 200)
end)

t.case("j scrolls, and the first line is kept", function()
  local pane = t.open_type(".viewer", {
    args = { file = put("/work/b.txt", ("line\n"):rep(500)) }, size = { cols = 40, rows = 5 },
  })
  t.key(pane, "j")
  t.key(pane, "j")
  t.eq(t.view(pane).fields.top, 3)
  t.eq(t.view(pane).rows[1], "   3 line")
end)
