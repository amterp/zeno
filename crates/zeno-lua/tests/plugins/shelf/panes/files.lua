local ui = require("zeno.ui")

return {
  content = "rows",
  args = { directory = "file" },
  fields = {
    selected = { type = "file", optional = true },
    filter = { type = "string", default = "" },
    note = { type = "string", default = "" },
    opened = { type = "string", default = "" },
  },
  open = function(view, args)
    view.scratch.files = zeno.fs.open_list(args.directory)
  end,
  keys = {
    enter = function(view) view.fields.opened = view.fields.selected.path end,
  },
  draw = function(view)
    return {
      ui.line({ { "Files", bold = true }, right = { { view.fields.note, fg = "yellow" } } }),
      ui.list({
        id = "files",
        source = view.scratch.files,
        selected = "selected",
        filter = "filter",
        empty = "No files",
        row = function(file)
          local bytes = view.size.cols >= 40 and file.file.size_bytes
          local size = bytes and { { bytes .. " B", dim = true } }
          return { { file.name, fg = file.directory and "blue" }, right = size, file = file.file }
        end,
      }),
      ui.input({ id = "note", field = "note", prompt = "Note: " }),
    }
  end,
}
