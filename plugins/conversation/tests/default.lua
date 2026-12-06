local t = require("muster.test")

local fallback = {
  ring = { ["*"] = { "*", "@human" } },
  allow = { ["*"] = { "*" } },
  membership = { "*" },
  delivery = "now",
  paused = false,
}

t.case("with no setting, new groups start with the daemon's fallback", function()
  t.eq(t.group_default(), fallback)
  t.eq(t.group_default("review"), fallback)
end)

t.case("the delivery setting reaches new groups without a reload", function()
  t.config{ delivery = "when_idle" }
  local policy = t.group_default("review")
  t.eq(policy.delivery, "when_idle")
  t.eq(policy.ring, fallback.ring)
  t.config{ delivery = "now" }
  t.eq(t.group_default().delivery, "now")
end)
