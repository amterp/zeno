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

  title = function(view) return ui.printable(view.fields.file.path:match("[^/]+$") or "/") end,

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

  changed = { file = open_file },

  draw = function(view)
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
        row = function(line)
          -- Blank until the file is known to be text, so that no bytes flash by.
          if view.scratch.is_text == nil then return {} end
          return { left = { { ("%4d "):format(line.number), dim = true } }, { line.text } }
        end,
      },
    }
  end,

  keys = {
    enter = function(view) view.fields.show_anyway = true end,
  },

  methods = {
    show = {
      args = {
        file   = "file",
        line   = { type = "int", optional = true },
        anyway = { type = "bool", default = false },
      },
      run = function(view, args)
        local shown = view.fields.file
        local is_new = shown.daemon ~= args.file.daemon or shown.path ~= args.file.path
        if is_new then view.fields.file = args.file end
        if is_new or args.line then view.fields.top = args.line or 1 end
        view.fields.show_anyway = args.anyway or (not is_new and view.fields.show_anyway)
      end,
    },
  },
}
