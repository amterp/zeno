local t = require("zeno.test")
local demo = require("lib.demo")

t.case("a resize leaves the demo agent's transcript on its pane", function()
  local marks = 0
  for mark in demo.agent:gmatch("133;A[^\\]*") do
    marks = marks + 1
    t.eq(mark, "133;A;redraw=0")
  end
  t.eq(marks, 1)
end)
