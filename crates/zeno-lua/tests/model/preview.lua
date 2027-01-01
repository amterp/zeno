local t = require("zeno.test")

local function check(what, got, want) t.eq(got, want, what) end

t.case("a page shows the address once the server says it, and keeps it over new code", function()
  t.spawn_fixture{
    { stdout = "ready\n" },
    { at = "1s", stdout = "Local: http://localhost:5173/\n" },
  }
  t.spawn_fixture{ { stdout = "ready\n" } }
  local page = t.open_type(".preview", { args = { directory = { daemon = "mac", path = "/site", kind = "directory" } } })
  local function written()
    t.finish(t.expect_intent{ intent = "canvas_write", pane = page }, "done")
    return t.view(page).document
  end
  t.eq(t.view(page).failed, nil)
  t.eq(t.view(page).document, nil)
  check("a document until there is an address", written().kind, "markdown")
  t.advance("1500ms")
  local document = written()
  check("then the address, in the same pane", { document.kind, document.url }, { "url", "http://localhost:5173/" })
  check("and on the machine that serves it", document.daemon, "mac")
  t.restart()
  t.advance("1500ms")
  t.expect_no_intent()
  check("new code leaves the page up", t.view(page).document.kind, "url")
end)
