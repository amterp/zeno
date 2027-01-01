-- A shell that follows one repository: a key stages what changed, and a method says how much.
local function count(view)
  view:load("count", function()
    local ran = zeno.exec({ "git", "status", "--porcelain" }, { cwd = view.fields.repo })
    if not ran.ok then view:fail(ran.error or ran.reason) end
    view.fields.changed = select(2, ran.stdout:gsub("\n", ""))
  end)
end

return {
  content = "shell",
  args = { repo = "file" },
  fields = {
    repo = { type = "file", optional = true },
    changed = { type = "int", default = 0 },
    wide = { type = "bool", default = false },
  },
  events = { staged = { changed = "int" } },

  title = function(view) return view.fields.repo.path:match("[^/]+$") end,

  open = function(view, args)
    view.fields.repo = view.fields.repo or args.repo
    count(view)
  end,

  resized = function(view) view.fields.wide = view.size.cols >= 100 end,

  keys = {
    ["cmd+ctrl+s"] = function(view)
      view:task("stage", function()
        local ran = zeno.exec({ "git", "add", "--all" }, { cwd = view.fields.repo })
        if not ran.ok then view:fail("git: " .. (ran.error or ran.reason)) end
        view:emit("staged", { changed = view.fields.changed })
      end)
    end,
    ["cmd+ctrl+r"] = count,
  },

  methods = {
    fetch = {
      args = {},
      run = function(view) return { ok = zeno.exec({ "git", "fetch" }, { cwd = view.fields.repo }).ok } end,
    },
    notes = {
      args = {},
      run = function(view)
        local repo = view.fields.repo
        local read = zeno.fs.read({ daemon = repo.daemon, path = repo.path .. "/NOTES" })
        if not read.ok then view:fail("no notes: " .. read.reason) end
        return { text = read.content, changed = view.fields.changed }
      end,
    },
  },
}
