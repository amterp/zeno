muster.group_defaults{
  default = {
    ring = { ["*"] = { "*", "@human" } },
    allow = { ["*"] = { "*" } },
    membership = { "*" },
    urgent = { "*" },
    delivery = "now",
    paused = false,
  },
}
