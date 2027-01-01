local ui = require("zeno.ui")

local function list_root(view) view.scratch.entries = zeno.fs.open_list(view.fields.root) end

local function show(view)
  local file = view.fields.selected
  if file and file.kind == "file" and zeno.pane(view.fields.viewer) then
    zeno.pane.call_latest(view.fields.viewer, "show", { file = file })
  end
end

return {
  content = "rows",

  title = function(view) return view.fields.root.path:match("[^/]+$") or "/" end,

  args = { root = { type = "file", optional = true } },

  fields = {
    root     = { type = "file" },
    filter   = { type = "string", default = "" },
    selected = { type = "file", optional = true },
    viewer   = { type = "pane", optional = true },
  },

  events = { opened = { file = "file" } },

  open = function(view, args)
    view.fields.root = view.fields.root or args.root or zeno.fs.file("~")
    list_root(view)
  end,

  changed = { root = list_root, selected = show },

  draw = function(view)
    return {
      ui.line { { view.fields.root.path, bold = true } },
      ui.list {
        id = "entries", source = view.scratch.entries,
        selected = "selected", filter = "filter",
        row = function(entry)
          return { { entry.name, fg = entry.directory and "blue" }, file = entry.file }
        end,
      },
    }
  end,

  keys = {
    h = function(view)
      local above = zeno.fs.parent(view.fields.root)
      if not above then return end
      view.fields.selected, view.fields.root, view.fields.filter = view.fields.root, above, ""
    end,
    enter = function(view)
      -- A file given on the command line has no `kind`. An entry of the list always says what it is.
      local entry = view.scratch.entries:get(view.fields.selected)
      if not entry then return end
      if entry.directory then
        view.fields.root, view.fields.filter = entry.file, ""
      else
        if not zeno.pane(view.fields.viewer) then
          view.fields.viewer = view:open_pane { type = ".viewer", args = { file = entry.file }, split = "right" }
        end
        view:emit("opened", { file = entry.file })
      end
    end,
  },

  methods = {
    reveal = {
      args = { file = "file" },
      run = function(view, args)
        local file = args.file
        local found = zeno.fs.stat(file)
        if not found.exists then view:fail(file.path .. " is not there") end
        view.fields.root, view.fields.filter = zeno.fs.parent(file) or file, ""
        view.fields.selected = { daemon = file.daemon, path = file.path, kind = found.kind }
      end,
    },
  },
}
