local ui = require("zeno.ui")

-- As git does, take a file for something else than text when there is a NUL near its start.
local LOOKED_AT_BYTES, LOOKED_AT_LINES = 8000, 512

local function is_text(lines)
  local left = LOOKED_AT_BYTES
  for _, line in ipairs(lines) do
    if line.text:sub(1, left):find("\0", 1, true) then return false end
    left = left - #line.text - 1
    if left <= 0 then break end
  end
  return true
end

local function open_file(view)
  local lines = zeno.fs.open_lines(view.fields.file)
  view.scratch.lines, view.scratch.is_text = lines, nil
  view:load("is_text", function()
    view.scratch.is_text = is_text(lines:items(1, LOOKED_AT_LINES) or {})
  end)
end

return {
  content = "rows",

  title = function(view) return view.fields.file.path:match("[^/]+$") or "/" end,

  args = { file = "file" },

  fields = {
    file = { type = "file" },
    top  = { type = "int", default = 1 },
    show_anyway = { type = "bool", default = false },
  },

  open = function(view, args)
    view.fields.file = view.fields.file or args.file
    open_file(view)
  end,

  changed = {
    file = function(view)
      view.fields.show_anyway = false
      open_file(view)
    end,
  },

  draw = function(view)
    local known = view.scratch.is_text ~= nil
    if view.scratch.is_text == false and not view.fields.show_anyway then
      return {
        ui.line { { "This file is not text.", dim = true } },
        ui.line { { "Return shows it anyway.", dim = true } },
      }
    end
    return {
      ui.list {
        id = "text", source = view.scratch.lines, top = "top", wrap = true,
        empty = "This file is empty",
        row = function(line) return known and { { ("%4d "):format(line.number), dim = true }, { line.text } } or {} end,
      },
    }
  end,

  keys = {
    enter = function(view) view.fields.show_anyway = true end,
  },

  methods = {
    show = {
      args = { file = "file", line = { type = "int", optional = true } },
      run = function(view, args) view.fields.file, view.fields.top = args.file, args.line or 1 end,
    },
  },
}
