local t = require("muster.test")

t.case("cost, warning and limit follow the pane's facts and settings", function()
  local pane = t.pane{}
  t.facts(pane, { cost_usd = 30 })
  t.eq(t.decorations(pane), {
    { key = "cost", kind = "badge", text = "$30.00", tone = "warn" },
  })
  local records = t.records()
  t.eq(records[#records].value, { usd = 30.0, limit_usd = 20, over = true })
  local answer = t.run_action("set_limit", { limit_usd = 40 }, { pane = pane })
  t.eq(answer.exit, 0)
  t.eq(t.decorations(pane)[1].tone, "neutral")
  records = t.records()
  t.eq(records[#records].value, { usd = 30.0, limit_usd = 40, over = false })
end)
