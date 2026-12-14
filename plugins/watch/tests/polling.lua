local t = require("muster.test")

t.case("polling validates the interval, command and regex before keeping a watch", function()
  local owner = t.pane{ callsign = "owner" }
  for _, invalid in ipairs({
    { "watch add --every 0s --cmd check", "--every must be greater than zero" },
    { "watch add --every 2s", "--every requires --cmd" },
    { "watch add --every 2s --cmd check --match [", "unclosed character class" },
  }) do
    local ran = t.run_command(invalid[1], { pane = owner })
    t.eq(ran.exit, 1)
    assert(ran.stderr:find(invalid[2], 1, true), ran.stderr)
  end
  t.eq(#t.run_command("watch list --json").json, 0)
  t.eq(#t.decorations(owner), 0)
end)
