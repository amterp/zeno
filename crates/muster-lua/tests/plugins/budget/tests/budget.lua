local t = require("muster.test")

t.case("cost, warning and limit follow the pane's facts and settings", function()
  local pane = t.pane{}
  t.facts(pane, { cost_usd = 30 })
  t.eq(t.decorations(pane), {
    { key = "cost", kind = "badge", text = "$30.00", tone = "warn" },
  })
  local records = t.records()
  t.eq(records[#records].value, { usd = 30.0, limit_usd = 20, over = true })
  local asked = t.run_action("set_limit", {}, { pane = pane, interactive = true })
  t.eq(asked.prompt.kind, "input")
  t.eq(asked.prompt.title, "Limit in dollars")
  t.eq(t.answer_prompt("40").exit, 0)
  t.eq(t.decorations(pane)[1].tone, "neutral")
  records = t.records()
  t.eq(records[#records].value, { usd = 30.0, limit_usd = 40, over = false })
end)

t.case("a limit that is not a number, or a dismissed question, changes nothing", function()
  local pane = t.pane{}
  t.facts(pane, { cost_usd = 30 })
  t.run_action("set_limit", {}, { pane = pane, interactive = true })
  t.eq(t.answer_prompt("lots").exit, 0)
  t.run_action("set_limit", {}, { pane = pane, interactive = true })
  t.eq(t.dismiss_prompt().exit, 0)
  t.eq(t.decorations(pane)[1].tone, "warn")
end)
