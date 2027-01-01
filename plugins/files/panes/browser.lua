local ui = require("zeno.ui")

local function list_root(view) view.scratch.entries = zeno.fs.open_list(view.fields.root) end

local function show(view)
  local file = view.fields.selected
  if file and file.kind == "file" and zeno.pane(view.fields.viewer) then
    zeno.pane.call_latest(view.fields.viewer, "show", { file = file })
  end
end

local function go_to(view, directory, selected)
  view.fields.root, view.fields.selected, view.fields.filter = directory, selected, ""
end

local function go_up(view)
  local above = zeno.fs.parent(view.fields.root)
  if above then go_to(view, above, view.fields.root) end
end

local function enter(view)
  local entry = view.scratch.entries:get(view.fields.selected)
  if not entry then return end
  if entry.directory then return go_to(view, entry.file) end
  if zeno.pane(view.fields.viewer) then
    zeno.pane.call_latest(view.fields.viewer, "show", { file = entry.file, anyway = true })
  else
    view.fields.viewer = view:open_pane { type = ".viewer", args = { file = entry.file }, split = "right" }
  end
  view:emit("opened", { file = entry.file })
end

local function is_same(one, other) return one.daemon == other.daemon and one.path == other.path end

-- Into the directory under the pointer, or else the one the pane shows.
local function take(view, files, target)
  local into = target and target.directory and target.file or view.fields.root
  local arriving = {}
  for _, file in ipairs(files) do
    local above = zeno.fs.parent(file)
    if not (above and is_same(above, into)) then arriving[#arriving + 1] = file end
  end
  if #arriving == 0 then return end
  view:task("copy", function()
    local copied = zeno.fs.copy(arriving, into)
    -- The list of a directory on another machine does not follow what changes there.
    if is_same(into, view.fields.root) then list_root(view) end
    -- In a task of its own, since a failure undoes what its task did, such as the new list. Under
    -- another name than the copies', so that it does not wait for the next one.
    if not copied.ok then view:task("copy_failed", function() view:fail(copied.error) end) end
  end)
end

return {
  content = "rows",

  title = function(view) return ui.printable(view.fields.root.path:match("[^/]+$") or "/") end,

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
      ui.line { { ui.printable(view.fields.root.path), bold = true }, cut = "start" },
      ui.list {
        id = "entries", source = view.scratch.entries,
        selected = "selected", filter = "filter",
        empty = "Nothing here",
        row = function(entry)
          return { { ui.printable(entry.name), fg = entry.directory and "blue" }, file = entry.file }
        end,
      },
    }
  end,

  drop = take,

  keys = { h = go_up, left = go_up, l = enter, right = enter, enter = enter },

  methods = {
    reveal = {
      args = { file = "file" },
      run = function(view, args)
        local above = zeno.fs.parent(args.file)
        if not above then return go_to(view, args.file) end
        -- A path from the command line does not say what is there, and `show` has to know.
        local found = zeno.fs.stat(args.file)
        local path = ui.printable(args.file.path)
        if not found.ok then view:fail(path .. ": " .. found.error) end
        if not found.exists then view:fail(path .. " is not there") end
        local file = {
          daemon = args.file.daemon, machine = args.file.machine, path = args.file.path,
          kind = found.kind == "directory" and "directory" or "file",
        }
        go_to(view, above, file)
      end,
    },
  },
}
