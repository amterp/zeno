local t = require("muster.test")

t.case("new groups reach others at once and let every member manage them", function()
  local policy = t.group_default("review")
  t.eq(policy, {
    ring = { ["*"] = { "*", "@human" } },
    allow = { ["*"] = { "*" } },
    membership = { "*" },
    urgent = { "*" },
    delivery = "now",
    paused = false,
  })
  t.eq(t.group_default(), policy)
end)
