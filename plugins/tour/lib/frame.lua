-- Where the practice window opens, in logical points from the primary display's top left.

local M = {}

local SHARE = 0.8
-- Where a share of the display would be shorter than this, the window takes all it can.
local ROOMY = { w = 1200, h = 750 }
local LARGEST = { w = 1600, h = 1000 }

local function display_of(displays, window)
  local primary
  for _, display in ipairs(displays) do
    if window and window.display == display.id then return display end
    if display.primary then primary = display end
  end
  return primary or displays[1]
end

local function length(usable, axis, at_least)
  local wanted = usable * SHARE
  if wanted < ROOMY[axis] then wanted = usable end
  wanted = math.max(math.min(wanted, LARGEST[axis]), at_least or 0)
  return math.floor(math.min(wanted, usable))
end

-- The frame centered on the display that `window`, the one the person started from, is on, and
-- that display's id. Nil when no display is known.
function M.practice(displays, window)
  local display = display_of(displays, window)
  local usable = display and (display.visible_frame or display.frame)
  if not usable then return nil end
  local from = window and window.frame or {}
  local w, h = length(usable.w, "w", from.w), length(usable.h, "h", from.h)
  return {
    x = math.floor(usable.x + (usable.w - w) / 2),
    y = math.floor(usable.y + (usable.h - h) / 2),
    w = w,
    h = h,
  }, display.id
end

return M
