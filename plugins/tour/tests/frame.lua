local t = require("zeno.test")
local frame = require("lib.frame")

local function display(id, x, y, w, h, primary)
  local rect = { x = x, y = y, w = w, h = h }
  return { id = id, frame = rect, visible_frame = rect, primary = primary or false }
end

local laptop = display("laptop", 0, 38, 1512, 944, true)
local desk = display("desk", 1512, 0, 3440, 1410)

t.case("the practice window takes most of the display, centered", function()
  t.eq({ frame.practice({ laptop }) }, { { x = 151, y = 132, w = 1209, h = 755 }, "laptop" })
end)

t.case("it opens on the display the person started from, and stops growing on a wide one", function()
  local from = { display = "desk", frame = { x = 1600, y = 100, w = 960, h = 600 } }
  t.eq({ frame.practice({ laptop, desk }, from) }, { { x = 2432, y = 205, w = 1600, h = 1000 }, "desk" })
end)

t.case("it fills a small display", function()
  local small = display("small", 0, 25, 1280, 775, true)
  t.eq(frame.practice({ small }), { x = 0, y = 25, w = 1280, h = 775 })
end)

t.case("it is no smaller than the window the person started from, and stays on the display", function()
  local from = { display = "laptop", frame = { x = 0, y = 38, w = 1400, h = 1200 } }
  t.eq(frame.practice({ laptop }, from), { x = 56, y = 38, w = 1400, h = 944 })
end)

t.case("a window on a display that is gone falls back to the primary one", function()
  local _, id = frame.practice({ desk, laptop }, { display = "gone" })
  t.eq(id, "laptop")
  t.eq(frame.practice({}), nil)
end)
