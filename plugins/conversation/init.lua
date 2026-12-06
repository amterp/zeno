muster.group_defaults{
  default = {
    ring = { ["*"] = { "*", "@human" } },
    allow = { ["*"] = { "*" } },
    membership = { "*" },
    delivery = "now",
    paused = false,
  },
}
