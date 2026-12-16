local function declare()
  local delivery = zeno.config.delivery
  zeno.group_defaults{ default = { delivery = delivery } }
end

declare()
zeno.on("config.changed", declare)
