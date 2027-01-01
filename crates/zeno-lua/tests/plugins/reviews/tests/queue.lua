local t = require("zeno.test")

local PRS = [==[[
  { "number": 7, "title": "Fix the tab order", "author": { "login": "ana" } },
  { "number": 9, "title": "Add pane types", "author": { "login": "bo" } }
]]==]

local function open()
  t.exec_fixture{ stdout = PRS }
  return t.open_type(".queue", { args = { repo = { daemon = "devenv", path = "/src/app" } } })
end

local function last_asked()
  local requests = t.exec_requests()
  return requests[#requests].argv
end

t.case("it lists what is open, and looks again every minute", function()
  local pane = open()
  t.eq(t.view(pane).fields.selected, 7)
  t.eq(#t.exec_requests(), 1)
  t.exec_fixture{ stdout = "[]" }
  t.advance("1m")
  t.eq(#t.exec_requests(), 2)
  t.eq(t.view(pane).fields.selected, nil)
end)

t.case("c asks for a comment on the selected one", function()
  local pane = open()
  t.key(pane, "c")
  t.eq(t.view(pane).fields.comment_on, 7)
  t.eq(t.view(pane).focus, "comment")
end)

t.case("comment posts, and is announced once gh has", function()
  local pane = open()
  t.exec_fixture{ at = "3s" }
  local call = t.call(pane, "comment", { pr = 9, body = "Looks good." }).call
  t.eq(t.view(pane).events, {})
  t.advance("3s")
  t.eq(t.call_ended(pane, call).ended, "done")
  t.eq(last_asked(), { "gh", "pr", "comment", "9", "--body", "Looks good." })
  t.eq(t.view(pane).events, { { name = "commented", value = { pr = 9 } } })
end)

t.case("a comment that gh refuses did not happen", function()
  local pane = open()
  t.exec_fixture{ exit_code = 1, stderr = "not logged in\n" }
  t.eq(t.call(pane, "comment", { pr = 9, body = "x" }), { ended = "refused", error = "gh: not logged in" })
  t.eq(t.view(pane).events, {})
end)

t.case("a comment is typed in the pane, and Return posts it", function()
  local pane = open()
  t.key(pane, "j")
  t.key(pane, "c")
  t.type_text(pane, "Looks good.")
  t.exec_fixture{}
  t.key(pane, "enter")
  t.eq(last_asked(), { "gh", "pr", "comment", "9", "--body", "Looks good." })
  t.eq(t.view(pane).fields, { repo = t.view(pane).fields.repo, selected = 9, draft = "" })
end)

t.case("Esc keeps what was typed for the next time", function()
  local pane = open()
  t.key(pane, "c")
  t.type_text(pane, "Almost")
  t.key(pane, "escape")
  t.eq(t.view(pane).fields.comment_on, nil)
  t.eq(t.view(pane).fields.draft, "Almost")
  t.eq(#t.exec_requests(), 1)
end)
