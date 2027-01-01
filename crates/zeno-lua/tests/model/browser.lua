local t = require("zeno.test")

local function check(what, got, want) t.eq(got, want, what) end

local function file(path, kind, daemon) return { daemon = daemon or "local", path = path, kind = kind } end

local function open(daemon)
  for _, path in ipairs({ "one.txt", "two.txt", "sub/deep.txt" }) do
    t.file_fixture(file("/repo/" .. path, nil, daemon), path)
  end
  return t.open_type(".browser", { args = { root = file("/repo", "directory", daemon) } })
end

local function name(given) return given.path:match("[^/]+$") end

t.case("a viewer shows the file that the browser selects", function()
  local browser = open()
  for _ = 1, 9 do t.key(browser, "j") end
  check("last entry is selected", name(t.view(browser).fields.selected), "two.txt")
  t.key(browser, "enter")
  t.key(browser, "enter")
  local opened = t.intents()
  check("two quick Enters open one viewer", #opened, 1)
  check("viewer opened", { opened[1].type, name(opened[1].args.file) }, { "shells.viewer", "two.txt" })
  t.key(browser, "k")
  local calls = t.latest_calls()
  check("viewer follows the selection", { calls[#calls].method, name(calls[#calls].args.file) }, { "show", "one.txt" })
  t.key(browser, "k")
  t.eq(name(t.view(browser).fields.selected), "sub")
  check("a directory leaves the viewer alone", #t.latest_calls(), #calls)
end)

t.case("the browser goes through directories and filters them", function()
  local browser = open()
  local function places() return { name(t.view(browser).fields.selected), name(t.view(browser).fields.root) } end
  t.key(browser, "/")
  t.type_text(browser, "two")
  check("a filter that hides the selected item moves it", places()[1], "two.txt")
  t.call(browser, "reveal", { file = file("/repo/sub/deep.txt", "file") })
  check("and after it", places(), { "deep.txt", "sub" })
  t.key(browser, "escape")
  t.key(browser, "h")
  check("h goes up, on the directory it left", places(), { "sub", "repo" })
end)

t.case("a file may be given without its kind", function()
  open()
  local args = { root = file("/repo", "directory") }
  local browser = t.open_type(".browser", { args = args, fields = { root = args.root, selected = file("/repo/sub") } })
  local function fields() return t.view(browser).fields end
  t.key(browser, "enter")
  check("a directory given without its kind is gone into", { name(fields().root), fields().viewer }, { "sub" })
  t.key(browser, "h")
  t.key(browser, "j")
  t.key(browser, "enter")
  t.call(browser, "reveal", { file = file("/repo/two.txt") })
  local calls = t.latest_calls()
  check("the viewer shows a revealed file given without its kind", name(calls[#calls].args.file), "two.txt")
  local missing = t.call(browser, "reveal", { file = file("/none") })
  check("a file that is not there is not revealed", { missing.ended, name(fields().selected) }, { "refused", "two.txt" })
end)

t.case("there is nothing above the top", function()
  open()
  local browser = t.open_type(".browser", { args = { root = file("/", "directory") } })
  t.key(browser, "h")
  check("h at the top stays there", { t.view(browser).fields.root.path, t.view(browser).notice }, { "/" })
end)

t.case("the files may be on another machine", function()
  local browser = open("devenv")
  check("a browser lists the other machine's files", t.view(browser).rows, { "/repo", "sub", "one.txt", "two.txt" })
  check("and what it selects names that machine", t.view(browser).fields.selected.daemon, "devenv")
  t.key(browser, "h")
  check("so does the directory above", t.view(browser).fields.root.daemon, "devenv")
  t.link("devenv", false)
  local gone = open("devenv")
  check("a list says which machine is away", t.view(gone).rows, { "/repo", "devenv is not connected" })
  t.link("devenv", true)
  check("and the list loads when it is back", t.view(gone).rows[2], "sub")
end)

t.case("a viewer shows the file it is told to, from the line it is told", function()
  t.file_fixture("/repo/one.txt", ("x\n"):rep(50))
  t.file_fixture("/repo/two.txt", ("y\n"):rep(50))
  local viewer = t.open_type(".viewer", { args = { file = file("/repo/one.txt", "file") }, size = { cols = 20, rows = 3 } })
  t.eq(t.view(viewer).rows, { "   1 x", "   2 x", "   3 x" })
  t.call(viewer, "show", { file = file("/repo/two.txt", "file"), line = 7 })
  t.eq({ t.view(viewer).rows[1], t.view(viewer).title }, { "   7 y", "two.txt" })
end)
