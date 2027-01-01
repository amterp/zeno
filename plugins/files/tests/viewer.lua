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

t.case("the file on screen stays where it is when it is shown again", function()
  local long = put("/work/b.txt", ("line\n"):rep(500))
  local pane = t.open_type(".viewer", { args = { file = long } })
  t.call(pane, "show", { file = long, line = 200 })
  t.call(pane, "show", { file = long, anyway = true })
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

t.case("a file that is not text shows its bytes only when asked", function()
  local picture = put("/work/a.png", "\137PNG\n\0\0\0\13IHDR\n")
  local pane = t.open_type(".viewer", { args = { file = picture } })
  t.eq(t.view(pane).rows[1], "This file is not text.")
  t.key(pane, "enter")
  t.eq(t.view(pane).rows[1]:sub(1, 5), "   1 ")

  local other = put("/work/b.png", "\0")
  t.call(pane, "show", { file = other })
  t.eq(t.view(pane).rows[1], "This file is not text.")
  t.call(pane, "show", { file = other, anyway = true })
  t.eq(t.view(pane).rows[1]:sub(1, 4), "   1")
  t.call(pane, "show", { file = put("/work/a.txt", "first\n") })
  t.eq(t.view(pane).rows[1], "   1 first")
end)

t.case("a NUL far into a file leaves it text", function()
  local log = put("/work/log.txt", ("line\n"):rep(2000) .. "\0\n")
  t.eq(t.view(t.open_type(".viewer", { args = { file = log } })).rows[1], "   1 line")
end)

t.case("a name with a line break in it shows that in the title", function()
  local pane = t.open_type(".viewer", { args = { file = put("/work/new\nline.txt", "text\n") } })
  t.eq(t.view(pane).title, "new\\nline.txt")
end)
