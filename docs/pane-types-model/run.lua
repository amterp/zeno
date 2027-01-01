-- Runs the types in `panes/` on the model and checks what they do. From this directory:
--     lua run.lua
local M = dofile("model.lua")
local checks, failed = 0, 0
local function check(what, got, want)
  checks = checks + 1
  if not M.same(got, want) then failed = failed + 1 print("FAILED " .. what, "got", got, "want", want) end
end
local dir = io.popen("mktemp -d"):read("l")
assert(os.execute(([[
  mkdir -p %s/repo/sub && cd %s/repo && git init -q . >/dev/null
  printf 'line 1\nline 2\nline 3\nline 4\nline 5\n' | tee one.txt > two.txt
  echo deep > sub/deep.txt
  git add -A && git -c user.name=t -c user.email=t@t commit -qm x
  sed 's/line 2/line two/' two.txt > one.txt && echo more >> two.txt
]]):format(dir, dir)))
local W = M.world()

print("== browser and viewer")
local root = zeno.fs.file(dir .. "/repo")
local b = M.open(W, "browser", { root = root })
check("keys before the list has loaded", select(1, b:key("j")), true)
b:show("before it loads")
M.run(W)
b:show("loaded")
check("and the move is made once it has", b.saved.selected.path:match("[^/]+$"), "one.txt")
for _ = 1, 9 do b:key("j") end
check("last entry is selected", b.saved.selected.path:match("[^/]+$"), "two.txt")
b:key("enter") b:key("enter")
local before = 0
for _ in pairs(W.panes) do before = before + 1 end
M.run(W)
local after = 0
for _ in pairs(W.panes) do after = after + 1 end
check("two quick Enters open one viewer", after - before, 1)
local v = W.panes[b.saved.viewer]
check("viewer opened", v.saved.file.path:match("[^/]+$"), "two.txt")
b:key("k") M.run(W)
check("a directory leaves the viewer alone", v.saved.file.path:match("[^/]+$"), "two.txt")
b:key("k") M.run(W)
check("viewer follows the selection", v.saved.file.path:match("[^/]+$"), "one.txt")
v:show("viewer")
b:set("filter", "two") M.run(W)
check("a filter that hides the selected item moves it", b.saved.selected.path:match("[^/]+$"), "two.txt")
b:call("reveal", { file = zeno.fs.file(dir .. "/repo/sub/deep.txt", "file") })
check("reveal keeps its file while the list loads", b.saved.selected.path:match("[^/]+$"), "deep.txt")
M.run(W)
check("and after it", { b.saved.selected.path:match("[^/]+$"), b.saved.root.path:match("[^/]+$") }, { "deep.txt", "sub" })
b:key("h") M.run(W)
check("h goes up, on the directory it left", { b.saved.selected.path:match("[^/]+$"), b.saved.root.path:match("[^/]+$") }, { "sub", "repo" })
local again = M.open(W, "browser", { root = zeno.fs.file("/") }, b.saved) M.run(W)
check("a restart brings back the fields, not the arguments", again.saved.selected.path:match("[^/]+$"), "sub")

local named = M.open(W, "browser", { root = root }) M.run(W)
named:set("selected", zeno.fs.file(dir .. "/repo/sub")) M.run(W)
named:key("enter") M.run(W)
check("a directory given without its kind is gone into", { named.saved.root.path:match("[^/]+$"), named.saved.viewer }, { "sub" })
named:key("h") M.run(W)
named:set("selected", zeno.fs.file(dir .. "/repo/one.txt")) named:key("enter") M.run(W)
named:call("reveal", { file = zeno.fs.file(dir .. "/repo/two.txt") }) M.run(W)
check("the viewer shows a revealed file given without its kind", W.panes[named.saved.viewer].saved.file.path:match("[^/]+$"), "two.txt")
local missing = named:call("reveal", { file = zeno.fs.file(dir .. "/none") }) M.run(W)
check("a file that is not there is not revealed", { missing.outcome, named.saved.selected.path:match("[^/]+$") }, { "refused", "two.txt" })
local top = M.open(W, "browser", { root = zeno.fs.file("/") }) M.run(W)
top:key("h") M.run(W)
check("h at the top stays there", { top.saved.root.path, top.error }, { "/" })

print("== git diff")
local d = M.open(W, "diff", { repo = root }, nil, 18)
check("a key while git runs", select(1, d:key("k")), true)
M.run(W)
d:show("loaded")
check("first file selected, its diff loaded", d.saved.selected, "one.txt")
d:key("tab") d:key("j") d:key("j")
check("tab moves the keys to the lines", d.saved.line, 3)
d:key("tab") d:key("j")
check("line starts over for another file", d.saved.line, 1)
d:key("k") d:key("j")
check("older loads were dropped", d.dropped >= 2, true)
M.run(W)
check("the diff on screen is drawn once for a key", d.draws, 1)
check("the last file wins", table.concat(d.screen, "\n"):match("diff %-%-git a/two.txt") and true, true)
d:show("second file")
d:key("s")
check("nothing announced before git has staged", #d.events, 0)
M.run(W)
check("staged", { d.events[1].name, d.events[1].value.path }, { "staged", "two.txt" })
check("the list moved on", d.saved.selected, "one.txt")
d:show("after staging")
local broken = M.open(W, "diff", { repo = zeno.fs.file(dir) }) M.run(W)
check("git's error reaches the pane", broken.error and broken.error:match("^git:") and true, true)
check("a missing argument makes no pane", select(2, M.open(W, "diff", {})), "`repo` is missing")
check("nor does an unknown one", select(2, M.open(W, "diff", { repo = root, x = 1 })), "no argument `x`")
local both = zeno.fs.file(dir .. "/both")
os.execute(("cp -R %s/repo %s/both && cd %s/both && git reset -q && echo x >> one.txt && echo x >> two.txt"):format(dir, dir, dir))
local d2 = M.open(W, "diff", { repo = both }) M.run(W)
d2:key("s") d2:key("j") d2:key("s") M.run(W)
check("two files staged quickly are both staged", { #d2.events, d2.error }, { 2 })

print("== log")
local l = M.open(W, "log", { command = { "kubectl", "logs", "-f", "web" } }, nil, 8)
local into = W.spawned.opts.into
local function lines(from, to)
  local t = {}
  for i = from, to do t[#t + 1] = { text = "line " .. i .. (i % 7 == 0 and " ERROR" or "") } end
  into:append(t) l:step(function() end, "appended")
end
lines(1, 20)
check("follows the end", l.saved.selected, 20)
l:key("k") lines(21, 30)
check("stays put after moving up", { l.saved.selected, l.saved.following }, { 19, false })
l:show("paused")
l:key("G") lines(31, 40)
check("G follows again", { l.saved.selected, l.saved.following }, { 40, true })
l:call("go_to", { line = 12 })
check("go_to", { l.saved.selected, l.saved.following }, { 12, false })
l:set("filter", "ERROR")
check("a filter moves to a line that is shown", l.saved.selected, 7 * (l.saved.selected // 7))
l:show("filtered")
check("no file or command", M.open(W, "log", {}).error, "give a file or a command")

print("== review queue")
local online, posted = true, {}
W.programs.gh = function(argv)
  if not online then return { ok = false, error = "not logged in" } end
  if argv[3] == "comment" then posted[#posted + 1] = argv[4] .. ": " .. argv[6] return { ok = true, stdout = "" } end
  return { ok = true, stdout = [[{ { number = 7, title = "Fix the tab order", author = { login = "ana" } },
    { number = 9, title = "Add pane types", author = { login = "bo" } } }]] }
end
local q = M.open(W, "queue", { repo = root }, nil, 6) M.run(W)
q:key("j") q:key("c")
check("the input has the keys", q.focus, "comment")
q:type("nice jobs")
check("letters bound in `keys` type", { q.saved.draft, q.saved.selected }, { "nice jobs", 9 })
q:show("commenting")
q:key("tab") q:key("k")
check("Tab leaves the input, and the comment keeps its pull request", { q.saved.selected, q.saved.comment_on }, { 7, 9 })
q:key("tab") q:key("enter")
check("Return submits and gives the keys back", { q.saved.comment_on, q.focus }, { nil, "prs" })
q:key("c") q:type("!") q:key("enter") M.run(W)
check("both comments are posted, in order", posted, { "9: nice jobs", "7: !" })
q:key("c") q:key("esc")
check("Esc cancels", q.saved.comment_on, nil)
local a = q:call("comment", { pr = 9, body = "ok" })
check("a call has no answer while it waits", a.outcome, nil)
M.run(W)
check("then it is done", a.outcome, "done")
check("a wrong argument is refused", q:call("comment", { pr = "9", body = "" }).message, "`pr` is not a int")
online = false
a = q:call("comment", { pr = 9, body = "ok" }) M.run(W)
check("`fail` after a wait is still a refusal", { a.outcome, a.message }, { "refused", "gh: not logged in" })
W.timers[#W.timers]() M.run(W)
check("a failed refresh keeps the list and says why", { #q.scratch.prs.items, q.error }, { 2, "gh: not logged in" })
check("an item can be read by its key", q.scratch.prs:get(9).title, "Add pane types")

W.programs.gh = function() return { ok = false, reason = "unknown", error = "devenv went away" } end
a = q:call("comment", { pr = 9, body = "ok" }) M.run(W)
check("a call whose command may have run is not a refusal", a.outcome, "unknown")

print("== lists that fill lists")
local detail = {}
local C = {
  content = "rows",
  fields = { group = { type = "string", optional = true }, pr = { type = "int", optional = true }, text = { type = "string", default = "none" } },
  open = function(view)
    view.scratch.groups, view.scratch.prs = zeno.list { key = "name" }, zeno.list { key = "number" }
    view.scratch.groups:set { { name = "mine" }, { name = "theirs" } }
  end,
  changed = {
    group = function(view) view.scratch.prs:set(view.fields.group == "mine" and { { number = 1 } } or { { number = 2 }, { number = 3 } }) end,
    pr = function(view) view.fields.text = "detail " .. view.fields.pr end,
  },
  draw = function(view)
    return {
      { piece = "list", id = "groups", source = view.scratch.groups, selected = "group", height = 2, row = function(g) return { { g.name } } end },
      { piece = "list", id = "prs", source = view.scratch.prs, selected = "pr", height = 2, row = function(p) return { { "#" .. p.number } } end },
      { piece = "line", { view.fields.text } },
    }
  end,
}
local c = M.open(W, C)
check("every list has settled when the pane opens", { c.saved.pr, c.saved.text }, { 1, "detail 1" })
c:key("j")
check("and after a key", { c.saved.group, c.saved.pr, c.saved.text }, { "theirs", 2, "detail 2" })
C.changed.text = function(view) view.fields.pr = view.fields.pr == 2 and 3 or 2 end
check("fields that chase each other fail", c:key("j") == true and c:key("k") == true, false)
check("and say which", c.error:match("keep changing") and true, true)

print("== a shell with a key and a method")
local sh = M.open(W, "bookmarks")
sh.directory = root.path
for _, k in ipairs { "l", "s", "enter" } do sh:key(k) end
sh:key("cmd+j")
check("only undeclared keys reach the program", sh.program, { "l", "s", "enter" })
check("the declared key ran the type's code", { #sh.saved.bookmarks, sh.events[1].name }, { 1, "bookmarked" })
check("a method answers from a shell", sh:call("bookmarks").result[1].path, root.path)
local program, spec = sh.program, sh.spec
sh:reload { content = "shell", fields = spec.fields, keys = { ["cmd+j"] = function() error("boom", 0) end } }
sh:key("cmd+j")
check("new code keeps the program and the fields", { sh.program == program, #sh.saved.bookmarks }, { true, 1 })
check("a key whose code fails never reaches the program", { #sh.program, sh.error }, { 3, "boom" })
sh:reload { content = "rows", fields = {}, draw = function() return {} end, keys = { q = function() end } }
sh:key("q")
check("code for another content is not run", { sh.detached, sh.program[4] }, { true, "q" })
sh:reload(spec)
sh:key("cmd+j")
check("and the type works again once it fits", { sh.detached, #sh.saved.bookmarks }, { false, 2 })
sh:reload(nil)
sh:key("x")
check("with its plugin off it is a plain shell", { sh.program[5], #sh.saved.bookmarks }, { "x", 2 })
local plain = M.open(W, { content = "shell" })
plain:key("cmd+j")
check("a type may be its content alone", plain.program, { "cmd+j" })

print("== a page")
local page = M.open(W, "preview", { directory = root })
check("a document until there is an address", page.document.kind, "markdown")
page:step(function() W.spawned.opts.on_lines { lines = { "ready", "Local: http://localhost:5173/" } } end, "on_lines")
check("then the address, in the same pane", { page.document.kind, page.document.url }, { "url", "http://localhost:5173/" })
check("and on the machine that serves it", page.document.daemon, "mac")
page:reload(page.spec)
check("new code leaves the page up", page.document.kind, "url")

print("== files on another machine")
os.execute(("mkdir -p %s/devenv%s && cp -R %s/repo %s/devenv%s/ && echo far > %s/devenv%s/repo/far.txt"):format(dir, dir, dir, dir, dir, dir, dir))
W.disks.devenv = dir .. "/devenv"
local far = zeno.fs.file(dir .. "/repo", "directory", "devenv")
local r = M.open(W, "browser", { root = far }) M.run(W)
check("a browser lists the other machine's files", table.concat(r.screen, "\n"):match("far%.txt"), "far.txt")
check("and what it selects names that machine", r.saved.selected.daemon, "devenv")
r:key("h")
check("so does the directory above", r.saved.root.daemon, "devenv")
os.execute(("cd %s/devenv%s/repo && echo x >> one.txt"):format(dir, dir))
local fd = M.open(W, "diff", { repo = far }) M.run(W)
W.ran = {}
fd:key("s") M.run(W)
check("git runs where the repository is", W.ran[1], "devenv")
W.away.devenv = true
local gone = M.open(W, "browser", { root = far }) M.run(W)
check("a list says which machine is away", gone.screen[2], "  devenv is not connected")
fd:key("r") M.run(W)
check("so does a command", fd.error, "git: devenv is not connected")
W.connect("devenv") M.run(W)
check("and the list loads when it is back", #gone.scratch.entries.items > 0, true)

print("== rules")
local st = b.view.fields
check("a nested write is refused", pcall(function() st.root.path = "x" end), false)
local w = M.open(W, "viewer", { file = zeno.fs.file(dir .. "/repo/one.txt", "file") }) M.run(W)
local draw = w.spec.draw
w.spec.draw = function(view) if view.fields.file.path:match("two") then error("boom", 0) end return draw(view) end
local shows = w.scratch.lines
w:call("show", { file = zeno.fs.file(dir .. "/repo/two.txt", "file") })
check("a failed draw undoes `scratch` with the fields", { w.saved.file.path:match("[^/]+$"), w.scratch.lines == shows }, { "one.txt", true })
b:step(function(view) view.scratch.entries:set {} error("boom", 0) end, "test")
check("and a change to a list", #b.scratch.entries.items > 0, true)
local late = W.panes[b.id]
b:step(function(view)
  view:load("x", function() zeno.exec { "true" } view.fields.filter = "old" end)
  view:cancel("x")
end, "test") M.run(W)
check("a canceled load changes nothing", late.saved.filter, "")
local ok = b:step(function(view) view.fields.filter = "zzz" error("boom", 0) end, "test")
check("a failed handler changes nothing", { ok, b.saved.filter }, { false, "" })
local e = b:step(function() zeno.exec { "true" } end, "test")
check("waiting outside a task is refused", { e, b.error:match("needs a load") and true }, { false, true })
b:step(function(view)
  view:task("t", function()
    view.fields.filter = "a" zeno.exec { "true" } view.fields.filter = "b" error("late", 0)
  end)
end, "test")
b:set("filter", "typed")
M.run(W)
check("a task that fails keeps what was typed while it waited", b.saved.filter, "typed")
print(("%d checks, %d failed"):format(checks, failed))
os.exit(failed == 0)
