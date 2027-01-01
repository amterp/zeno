local t = require("zeno.test")

local repo = { daemon = "devenv", path = "/src/app" }

local function open()
  t.exec_fixture{ stdout = " M a\n M b\n" }
  return t.open_type("shelf.repo", { args = { repo = repo } })
end

t.case("opening one counts what changed, on the machine of the repository", function()
  local pane = open()
  local view = t.view(pane)
  t.eq(view.title, "app")
  t.eq(view.fields.changed, 2)
  local asked = t.exec_requests()[1]
  t.eq(asked.argv, { "git", "status", "--porcelain" })
  t.eq(asked.cwd.daemon, "devenv")
end)

t.case("a key stages, and another key goes on while it waits", function()
  local pane = open()
  t.exec_fixture{ at = "5s" }
  t.exec_fixture{ stdout = " M a\n" }
  t.key(pane, "cmd+ctrl+s")
  t.key(pane, "cmd+ctrl+r")
  t.eq(t.view(pane).fields.changed, 1)
  t.eq(t.view(pane).events, {})
  t.advance("5s")
  t.eq(t.view(pane).events, { { name = "staged", value = { changed = 1 } } })
end)

t.case("a program that fails is told in the pane until the next key", function()
  local pane = open()
  t.exec_fixture{ exit_code = 128, stderr = "fatal: index.lock exists\n" }
  t.key(pane, "cmd+ctrl+s")
  t.eq(t.view(pane).notice, "git: fatal: index.lock exists")
  t.exec_fixture{}
  t.key(pane, "cmd+ctrl+r")
  t.eq(t.view(pane).notice, nil)
end)

t.case("a method reads a file on the repository's machine, while it can be reached", function()
  local pane = open()
  t.file_fixture({ daemon = "devenv", path = "/src/app/NOTES" }, "buy milk")
  t.eq(t.call(pane, "notes"), { ended = "done", value = { text = "buy milk", changed = 2 } })
  t.link("devenv", false)
  t.eq(t.call(pane, "notes"), { ended = "refused", error = "no notes: unreachable" })
end)

t.case("it hears of a new size, and keeps its fields through a reload and a restart", function()
  local pane = open()
  t.resize(pane, { cols = 120, rows = 40 })
  t.eq(t.view(pane).fields.wide, true)
  for _, again in ipairs({ t.reload, t.restart, t.handoff }) do
    t.exec_fixture{ stdout = " M a\n" }
    again()
    t.eq(t.view(pane).fields.wide, true)
    t.eq(t.view(pane).fields.changed, 1)
  end
end)

t.case("a call whose code is loaded again has an unknown end", function()
  local pane, other = open(), open()
  t.exec_fixture{ at = "5s" }
  local call = t.call(pane, "fetch").call
  t.eq(pcall(t.call_ended, other, call), false)
  t.exec_fixture{}
  t.exec_fixture{}
  t.reload()
  t.advance("5s")
  t.eq(t.call_ended(pane, call).ended, "unknown")
end)

t.case("what a type does not have is refused by name", function()
  local pane = open()
  t.eq(pcall(t.key, pane, "cmd+x"), false)
  t.eq(pcall(t.call, pane, "none"), false)
  t.eq(pcall(t.open_type, "shelf.repo", { args = { rpeo = repo } }), false)
  t.eq(pcall(t.open_type, "shelf.none", {}), false)
end)
