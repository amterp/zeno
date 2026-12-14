local t = require("muster.test")

t.case("a detached watch requires an explicit lifetime and delivery", function()
  local pane = t.pane{ callsign = "owner" }
  for _, argv in ipairs({
    "watch add",
    "watch add --forever",
    "watch add --wake owner",
    "watch add --detached --wake owner",
  }) do
    local result = t.run_command(argv)
    t.eq(result.exit, 1)
    assert(result.stderr:find("detached watches require", 1, true), result.stderr)
  end
  local result = t.run_command("watch add --detached --forever", { pane = pane })
  t.eq(result.exit, 1)
  assert(result.stderr:find("delivery target", 1, true), result.stderr)
end)

t.case("management refuses unknown ids and ambiguous selectors", function()
  t.eq(#t.run_command("watch list --json").json, 0)
  t.eq(t.run_command("watch show w_55").exit, 1)
  t.eq(t.run_command("watch cancel w_55").exit, 1)
  t.eq(t.run_command("watch cancel w_55 --all").exit, 1)
  t.eq(t.run_command("watch cancel --all").stdout, "Cancelled 0 watches")
end)
