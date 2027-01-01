local t = require("zeno.test")

local function file(path, kind) return { daemon = "devenv", path = path, kind = kind } end

local function open(root)
  for path, text in pairs({
    ["/work/a.txt"] = "first\nsecond\n", ["/work/b.txt"] = "other\n", ["/work/src/main.rs"] = "fn main() {}\n",
  }) do
    t.file_fixture(file(path), text)
  end
  return t.open_type(".browser", { args = { root = file(root or "/work") } })
end

local function paths(pane)
  local fields = t.view(pane).fields
  return { fields.root.path, fields.selected and fields.selected.path }
end

local function names(pane)
  local names = {}
  for _, row in ipairs(t.rows(pane)) do names[#names + 1] = row.text end
  return names
end

local function shown()
  local files = {}
  for _, call in ipairs(t.latest_calls()) do
    files[#files + 1] = call.method .. " " .. call.args.file.path
  end
  return files
end

local function reveal(pane, path) return t.call(pane, "reveal", { file = file(path) }) end

t.case("it opens on the first entry, and directories come first", function()
  local pane = open()
  t.eq(paths(pane), { "/work", "/work/src" })
  t.eq(t.view(pane).title, "work")
end)

t.case("Return goes into a directory, and h goes up to the directory it left", function()
  local pane = open()
  t.key(pane, "enter")
  t.eq(paths(pane), { "/work/src", "/work/src/main.rs" })
  t.key(pane, "h")
  t.eq(paths(pane), { "/work", "/work/src" })
end)

t.case("a name with a line break in it shows that, and still stands for its file", function()
  t.file_fixture(file("/odd/a\nb/new\nline.txt"), "text\n")
  local pane = open("/odd/a\nb")
  local view = t.view(pane)
  t.eq({ view.title, view.rows[1], view.rows[2] }, { "a\\nb", "/odd/a\\nb", "new\\nline.txt" })
  t.eq(paths(pane), { "/odd/a\nb", "/odd/a\nb/new\nline.txt" })
end)

t.case("h stays at the top directory", function()
  local pane = open("/")
  t.key(pane, "h")
  t.eq(paths(pane)[1], "/")
  t.eq(t.view(pane).notice, nil)
end)

t.case("a file dropped on a directory goes into it, and one dropped elsewhere into the one shown", function()
  local pane = open()
  t.file_fixture({ daemon = "laptop", path = "/home/new.txt" }, "new\n")
  local new = { { daemon = "laptop", path = "/home/new.txt" } }
  t.drop(pane, new, { row = 2 })
  t.drop(pane, new, { row = 3 })
  t.drop(pane, new)
  reveal(pane, "/work/new 2.txt")
  t.eq(paths(pane), { "/work", "/work/new 2.txt" })
  reveal(pane, "/work/src/new.txt")
  t.eq(paths(pane), { "/work/src", "/work/src/new.txt" })
end)

t.case("a file that is dropped in the directory it is in stays one file", function()
  local pane = open()
  t.drop(pane, { file("/work/a.txt"), file("/work/b.txt") }, { row = 4 })
  t.eq(reveal(pane, "/work/a 2.txt").ended, "refused")
  t.drop(pane, { file("/work/a.txt") }, { row = 2 })
  reveal(pane, "/work/src/a.txt")
  t.eq(paths(pane)[1], "/work/src")
end)

t.case("a test may drop a file of this machine by its path alone", function()
  t.file_fixture("/work/a.txt", "here\n")
  local root = { daemon = "local", path = "/work" }
  local pane = t.open_type(".browser", { args = { root = root } })
  t.drop(pane, { "/work/./a.txt" })
  t.eq(names(pane), { "/work", "a.txt" })
end)

t.case("Return opens a viewer beside the browser, which then follows the selection", function()
  local pane = open()
  reveal(pane, "/work/a.txt")
  t.eq(shown(), {})

  t.key(pane, "enter")
  local viewer = t.view(pane).fields.viewer
  t.expect_intent{
    intent = "new", pane = viewer,
    placement = { beside = pane.id, split = "right" },
  }
  local events = t.view(pane).events
  t.eq({ #events, events[1].name, events[1].value.file.path }, { 1, "opened", "/work/a.txt" })

  reveal(pane, "/work/b.txt")
  t.eq(shown(), { "show /work/b.txt" })
  t.key(pane, "enter")
  t.eq(t.view(pane).fields.viewer, viewer)
  t.expect_no_intent()
  local calls = t.latest_calls()
  t.eq(calls[#calls].args.anyway, true)
end)

t.case("a directory named without its kind is gone into and never shown", function()
  local pane = open()
  reveal(pane, "/work/a.txt")
  t.key(pane, "enter")
  t.eq(reveal(pane, "/work/src").ended, "done")
  t.eq(paths(pane), { "/work", "/work/src" })
  t.eq(shown(), {})
  t.key(pane, "enter")
  t.eq(paths(pane), { "/work/src", "/work/src/main.rs" })
end)

t.case("what is not there is not revealed", function()
  local pane = open()
  t.eq(reveal(pane, "/work/none"), { ended = "refused", error = "/work/none is not there" })
  t.eq(paths(pane), { "/work", "/work/src" })
end)

t.case("a restart, a reload and a handoff keep the place", function()
  local pane = open()
  reveal(pane, "/work/src/main.rs")
  for _, again in ipairs({ t.restart, t.reload, t.handoff }) do
    again()
    t.eq(paths(pane), { "/work/src", "/work/src/main.rs" })
  end
end)

t.case("the action opens a browser in the directory of its pane", function()
  local otter = t.pane{ callsign = "otter", directory = "/work" }
  t.run_action("open", {}, { pane = otter.id })
  t.expect_intent{ intent = "new", placement = { beside = otter.id, split = "right" } }
end)

t.case("the action opens a browser in the home directory from a pane with no directory", function()
  local otter = t.pane{ callsign = "otter", directory = "" }
  t.run_action("open", {}, { pane = otter.id })
  t.expect_intent{ intent = "new", placement = { beside = otter.id, split = "right" } }
end)

t.case("j and Return open what is selected, and the rows say where it is", function()
  local pane = open()
  t.key(pane, "j")
  t.key(pane, "enter")
  t.eq(t.view(pane).events[1].value.file.path, "/work/a.txt")
  local rows = t.rows(pane)
  t.eq({ rows[1].text, rows[2].text, rows[3].text, rows[4].text }, { "/work", "src", "a.txt", "b.txt" })
  t.eq({ rows[2].parts[1].fg, rows[3].selected, rows[3].file.path }, { "blue", true, "/work/a.txt" })
end)

t.case("a filter is left behind with its directory", function()
  local pane = open()
  t.key(pane, "/")
  t.type_text(pane, "sr")
  t.key(pane, "enter")
  t.eq(t.view(pane).fields.filter, "sr")
  t.key(pane, "enter")
  t.eq(paths(pane), { "/work/src", "/work/src/main.rs" })
  t.eq(t.view(pane).fields.filter, "")
end)
