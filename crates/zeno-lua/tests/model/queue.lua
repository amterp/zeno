local t = require("zeno.test")

local function check(what, got, want) t.eq(got, want, what) end

local PRS = [=[[{ "number": 7, "title": "Fix the tab order", "author": { "login": "ana" } },
  { "number": 9, "title": "Add pane types", "author": { "login": "bo" } }]]=]

local function open()
  t.exec_fixture{ stdout = PRS }
  local args = { repo = { daemon = "devenv", path = "/src/app" } }
  return t.open_type(".queue", { args = args, size = { cols = 60, rows = 6 } })
end

t.case("a comment is written while the list can still be gone through", function()
  local queue = open()
  local function fields() return t.view(queue).fields end
  t.eq(t.view(queue).rows, {
    "#7     Fix the tab order                        ana",
    "#9     Add pane types                           bo",
  })
  t.key(queue, "j")
  t.key(queue, "c")
  check("the input has the keys", t.view(queue).focus, "comment")
  for letter in ("nicejob"):gmatch(".") do t.key(queue, letter) end
  check("letters bound in `keys` type", { fields().draft, fields().selected }, { "nicejob", 9 })
  t.key(queue, "tab")
  t.key(queue, "k")
  check("Tab leaves the input, and the comment keeps its pull request", { fields().selected, fields().comment_on }, { 7, 9 })
  t.key(queue, "tab")
  t.exec_fixture{ at = "1s" }
  t.exec_fixture{}
  t.key(queue, "enter")
  check("Return submits and gives the keys back", fields().comment_on, nil)
  t.key(queue, "c")
  t.type_text(queue, "!")
  t.key(queue, "enter")
  t.advance("1s")
  local posted = {}
  for _, asked in ipairs(t.exec_requests()) do
    if asked.argv[3] == "comment" then posted[#posted + 1] = asked.argv[4] .. ": " .. asked.argv[6] end
  end
  check("both comments are posted, in order", posted, { "9: nicejob", "7: !" })
  t.key(queue, "c")
  t.key(queue, "escape")
  check("Esc cancels", fields().comment_on, nil)
end)

t.case("a comment is posted for a caller", function()
  local queue = open()
  t.exec_fixture{ at = "1s" }
  local call = t.call(queue, "comment", { pr = 9, body = "ok" })
  check("a call has no answer while it waits", call.waits, true)
  t.advance("1s")
  check("then it is done", t.call_ended(queue, call.call).ended, "done")
  local taken, why = pcall(t.call, queue, "comment", { pr = "nine", body = "" })
  check("a wrong argument is refused", taken, false)
  t.eq(tostring(why):find("`pr`", 1, true) ~= nil, true, tostring(why))
end)

t.case("the list is fetched again every minute", function()
  local queue = open()
  local before = t.view(queue).rows
  t.exec_fixture{ exit_code = 1, stderr = "not logged in" }
  t.advance("1m")
  check("a failed refresh keeps the list and says why", { t.view(queue).rows, t.view(queue).notice }, { before, "gh: not logged in" })
end)
