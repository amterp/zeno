//! A page of a type in a plugin's own tests, which answer as a daemon does.

use zeno_lua::testing::run_files;

use crate::pane_code::source;

const PAGE: &str = r#"return {
  content = "web",
  fields = { has_size = { type = "bool", default = true } },
  open = function(view) view.fields.has_size = view.size ~= nil end,
}"#;

const INIT: &str = r#"
zeno.action("write", { title = "Write", pane = "required", args = { daemon = { type = "string" } } },
  function(ctx)
    local written = zeno.canvas.write(ctx.pane, { operation = ctx.args.daemon, kind = "url",
      url = "http://localhost:3000/", daemon = ctx.args.daemon, await = true })
    return tostring(written.revision)
  end)
zeno.action("read", { title = "Read", args = { pane = { type = "string" } } }, function(ctx)
  local page, why = zeno.canvas.read(ctx.args.pane)
  if not page then return why end
  return page.revision .. " " .. page.daemon .. " " .. zeno.pane(ctx.args.pane).canvas.daemon
end)
"#;

const CASES: &str = r#"
local t = require("zeno.test")

t.case("a page has no size", function()
  local pane = t.open_type(".page")
  t.eq(t.view(pane).fields.has_size, false)
  t.restart()
  t.eq(t.view(pane).fields.has_size, false)
  for _, give in ipairs({
    function() t.resize(pane, { cols = 10, rows = 10 }) end,
    function() t.open_type(".page", { size = { cols = 10, rows = 10 } }) end,
  }) do
    local ok, why = pcall(give)
    t.eq(ok, false)
    t.eq(tostring(why):find("no size in cells", 1, true) ~= nil, true, tostring(why))
  end
end)

t.case("a page is read as it was written, and the writer hears the same revision", function()
  local pane = t.open_type(".page")
  local function read() return t.run_action("read", { pane = pane.id }).stdout end
  t.eq(read(), "cannot")
  for revision, daemon in ipairs({ "d1", "d2" }) do
    local wrote = t.run_action("write", { daemon = daemon }, { pane = pane })
    t.eq(wrote.waits, true, wrote.stderr)
    t.finish(t.expect_intent{ intent = "canvas_write", pane = pane }, "done")
    t.eq(t.resumed().stdout, tostring(revision))
    t.eq(read(), revision .. " " .. daemon .. " " .. daemon)
  end
  t.close(pane)
  t.eq(read(), "no_pane")
end)
"#;

#[test]
fn a_page_in_a_plugin_s_test_answers_as_on_a_daemon() {
    let files = [("init.lua", INIT), ("panes/page.lua", PAGE)];
    let report = run_files(&source(&files), &[("page.lua", CASES)], "test".to_string());
    assert!(report.passed(), "\n{}", report.render());
}
