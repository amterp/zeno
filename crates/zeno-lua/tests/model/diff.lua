local t = require("zeno.test")

local function check(what, got, want) t.eq(got, want, what) end

local function diff(path) return "diff --git a/" .. path .. "\n@@ -1 +1 @@\n-was\n+is\n" end

t.case("the diff follows the selected file", function()
  t.exec_fixture{ stdout = "one.txt\0two.txt\0" }
  t.exec_fixture{ stdout = diff("one.txt") }
  local args = { repo = { daemon = "devenv", path = "/src/app" } }
  local pane = t.open_type(".diff", { args = args, size = { cols = 40, rows = 18 } })
  local function fields() return t.view(pane).fields end
  check("first file selected, its diff loaded", { fields().selected, t.view(pane).rows[8] }, { "one.txt", "diff --git a/one.txt" })
  t.key(pane, "tab")
  t.key(pane, "j")
  t.key(pane, "j")
  check("tab moves the keys to the lines", fields().line, 3)
  t.key(pane, "tab")
  t.exec_fixture{ at = "1s", stdout = diff("two.txt") }
  t.key(pane, "j")
  check("line starts over for another file", { fields().selected, fields().line }, { "two.txt", 1 })
  t.advance("1s")
  check("the last file wins", t.view(pane).rows[8], "diff --git a/two.txt")
  t.exec_fixture{ at = "1s" }
  t.exec_fixture{ stdout = "one.txt\0" }
  t.exec_fixture{ stdout = diff("one.txt") }
  t.key(pane, "s")
  check("nothing announced before git has staged", t.view(pane).events, {})
  t.advance("1s")
  check("staged", t.view(pane).events, { { name = "staged", value = { path = "two.txt" } } })
  check("the list moved on", { fields().selected, t.view(pane).rows[8] }, { "one.txt", "diff --git a/one.txt" })
end)
