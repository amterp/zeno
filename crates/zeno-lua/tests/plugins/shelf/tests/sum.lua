local t = require("zeno.test")

t.case("a pane whose first command cannot be told is not made", function()
  t.open_type("shelf.sum", { args = { sum = "1 + 1" } })
  local made, why = pcall(t.open_type, "shelf.sum", { args = { sum = "" } })
  t.eq(made, false)
  t.eq(tostring(why):find("Give a sum.", 1, true) ~= nil, true, tostring(why))
  t.open_type("shelf.sum", { args = { sum = "" }, command = "date" })
end)
