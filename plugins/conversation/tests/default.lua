local t = require("zeno.test")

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

t.case("list settings reach new groups and can be removed without a reload", function()
  t.config{
    may_override = { "@human" },
    ring = { "reviewer" },
    allow = { "@human", "reviewer" },
    membership = { "author", "reviewer" },
  }
  local policy = t.group_default("review")
  t.eq(policy.may_override, { "@human" })
  t.eq(policy.ring, { ["*"] = { "reviewer" } })
  t.eq(policy.allow, { ["*"] = { "@human", "reviewer" } })
  t.eq(policy.membership, { "author", "reviewer" })
  t.config{}
  t.eq(t.group_default("review"), fallback)
end)
