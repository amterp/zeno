local ui = require("zeno.ui")

local function git(view, ...)
  local ran = zeno.exec({ "git", ... }, { cwd = view.fields.repo })
  if not ran.ok then view:fail("git: " .. (ran.error or ran.reason)) end
  return ran.stdout
end

local function load_files(view)
  view:load("files", function()
    local files = {}
    for path in git(view, "diff", "--name-only", "-z"):gmatch("[^%z]+") do
      files[#files + 1] = { path = path }
    end
    view.scratch.files:set(files)
  end)
end

local function load_lines(view)
  local path = view.fields.selected
  if not path then
    view:cancel("lines")
    return view.scratch.lines:set {}
  end
  view:load("lines", function()
    local lines = {}
    for text in git(view, "diff", "--", path):gmatch("([^\n]*)\n") do lines[#lines + 1] = { text = text } end
    view.scratch.lines:set(lines)
  end)
end

local COLORS = { ["+"] = "green", ["-"] = "red", ["@"] = "cyan" }

return {
  content = "rows",

  title = function(view) return "diff " .. view.fields.repo.path:match("[^/]+$") end,

  args = { repo = "file" },

  fields = {
    repo     = { type = "file" },
    selected = { type = "string", optional = true },
    line     = { type = "int", optional = true },
  },

  events = { staged = { path = "string" } },

  open = function(view, args)
    view.fields.repo = view.fields.repo or args.repo
    view.scratch.files = zeno.list { key = "path" }
    view.scratch.lines = zeno.list { text = "text" }
    load_files(view)
    load_lines(view)
  end,

  changed = {
    selected = function(view)
      view.fields.line = nil
      load_lines(view)
    end,
  },

  draw = function(view)
    return {
      ui.list {
        id = "files", source = view.scratch.files, selected = "selected", height = 6,
        empty = "Nothing to stage",
        row = function(file) return { { file.path } } end,
      },
      ui.line { { view.fields.selected or "", bold = true } },
      ui.list {
        id = "lines", source = view.scratch.lines, selected = "line", wrap = true,
        row = function(line) return { { line.text, fg = COLORS[line.text:sub(1, 1)] } } end,
      },
    }
  end,

  keys = {
    r = load_files,
    s = function(view)
      local path = view.fields.selected
      if not path then return end
      view:task("stage", function()
        git(view, "add", "--", path)
        view:emit("staged", { path = path })
        load_files(view)
      end)
    end,
  },
}
