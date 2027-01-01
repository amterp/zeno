local ui = require("zeno.ui")

local function start(view)
  if view.fields.file then
    view.scratch.lines = zeno.fs.open_lines(view.fields.file, { follow = true })
  else
    view.scratch.lines = zeno.list { text = "text", max_items = 100000 }
    zeno.spawn(view.fields.command, {
      into = view.scratch.lines,
      on_exit = function(ended) view.scratch.ended = ended.exit_code end,
    })
  end
end

return {
  content = "rows",

  title = function(view) return view.fields.file and view.fields.file.path or table.concat(view.fields.command, " ") end,

  args = {
    file    = { type = "file", optional = true },
    command = { type = "list", of = "string", optional = true },
  },

  fields = {
    file      = { type = "file", optional = true },
    command   = { type = "list", of = "string", optional = true },
    filter    = { type = "string", default = "" },
    selected  = { type = "int", optional = true },
    following = { type = "bool", default = true },
  },

  open = function(view, args)
    view.fields.file = view.fields.file or args.file
    view.fields.command = view.fields.command or args.command
    if not view.fields.file and not view.fields.command then view:fail("give a file or a command") end
    start(view)
  end,

  draw = function(view)
    local ended = view.scratch.ended
    return {
      ui.list {
        id = "lines", source = view.scratch.lines, wrap = true,
        selected = "selected", filter = "filter", follow = "following",
        row = function(line)
          return { { line.text, fg = line.text:find("ERROR", 1, true) and "red" } }
        end,
      },
      ui.line {
        { ended and "exited " .. ended or view.fields.following and "following" or "paused", dim = true },
        right = { { tostring(view.fields.selected or ""), dim = true } },
      },
    }
  end,

  keys = { f = function(view) view.fields.following = not view.fields.following end },

  methods = {
    go_to = {
      args = { line = "int" },
      run = function(view, args) view.fields.following, view.fields.selected = false, args.line end,
    },
  },
}
