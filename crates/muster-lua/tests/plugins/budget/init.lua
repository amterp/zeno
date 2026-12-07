local function limit_of(pane)
  return pane:store():get("limit_usd") or pane:config().limit_usd
end

local function show_cost(pane)
  local cost = pane.facts and pane.facts.cost_usd
  if not cost then
    pane:undecorate("cost")
    pane:delete_record("budget", "cost")
    return
  end
  local limit = limit_of(pane)
  local over = cost >= limit
  pane:decorate("cost", {
    kind = "badge", text = string.format("$%.2f", cost), tone = over and "warn" or "neutral",
  })
  pane:set_record("budget", "cost", { usd = cost, limit_usd = limit, over = over })
end

muster.on({ "pane.facts", "pane.session" }, function(ev)
  local pane = muster.pane(ev.pane)
  if pane then show_cost(pane) end
end)

muster.action("set_limit", {
  title = "Budget: set this pane's limit", pane = "required", interactive = true,
}, function(ctx)
  local limit = tonumber(ui.input{ title = "Limit in dollars", placeholder = "20" } or "")
  -- The prompt may have been up a while, so the pane is read again before it is acted on.
  local pane = muster.pane(ctx.pane.pane)
  if not limit or not pane then return end
  pane:store():set("limit_usd", limit)
  show_cost(pane)
end)
