local ui = require("zeno.ui")

local function open_file(view) view.scratch.lines = zeno.fs.open_lines(view.fields.file) end

return {
  content = "rows",

  title = function(view) return view.fields.file.path:match("[^/]+$") or "/" end,

  args = { file = "file" },

  fields = {
    file = { type = "file" },
    top  = { type = "int", default = 1 },
  },

  open = function(view, args)
    view.fields.file = view.fields.file or args.file
    open_file(view)
  end,

  changed = { file = open_file },

  draw = function(view)
    return {
      ui.list {
        id = "text", source = view.scratch.lines, top = "top", wrap = true,
        empty = "This file is empty",
        row = function(line) return { { ("%4d "):format(line.number), dim = true }, { line.text } } end,
      },
    }
  end,

  methods = {
    show = {
      args = { file = "file", line = { type = "int", optional = true } },
      run = function(view, args) view.fields.file, view.fields.top = args.file, args.line or 1 end,
    },
  },
}
