local function declare()
  local config = zeno.config
  zeno.group_defaults{
    default = {
      delivery = config.delivery,
      may_override = config.may_override,
      ring = config.ring and { ["*"] = config.ring },
      allow = config.allow and { ["*"] = config.allow },
      membership = config.membership,
    },
  }
end

declare()
zeno.on("config.changed", declare)
