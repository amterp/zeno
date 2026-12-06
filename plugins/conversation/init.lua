local function declare()
  local delivery = muster.config.delivery
  muster.group_defaults{ default = { delivery = delivery } }
end

declare()
muster.on("config.changed", declare)
