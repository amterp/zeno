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

t.case("the demo scripts keep to the theme's own colors", function()
  for _, script in ipairs({ demo.agent, demo.helper }) do
    assert(not script:find("[34]8;[25];"), "a color outside the terminal's 16")
  end
end)

-- dash takes the first byte of a character after a bare variable name as part of the name.
t.case("no variable in the demo scripts runs into a character outside ASCII", function()
  for _, script in ipairs({ demo.agent, demo.helper }) do
    t.eq(script:match("%$[%a_][%w_]*[\128-\255]"), nil)
  end
end)
