local ui = require("zeno.ui")

local function gh(view, ...)
  local ran = zeno.exec({ "gh", "pr", ... }, { cwd = view.fields.repo })
  if not ran.ok then view:fail("gh: " .. (ran.error or ran.reason)) end
  return ran.stdout
end

local function refresh(view)
  view:load("prs", function()
    view.scratch.prs:set(zeno.json.decode(gh(view, "list", "--json", "number,title,author")))
  end)
end

return {
  content = "rows",

  title = function(view) return "reviews " .. view.fields.repo.path:match("[^/]+$") end,

  args = { repo = "file" },

  fields = {
    repo       = { type = "file" },
    selected   = { type = "int", optional = true },
    draft      = { type = "string", default = "" },
    comment_on = { type = "int", optional = true },
  },

  events = { commented = { pr = "int" } },

  open = function(view, args)
    view.fields.repo = view.fields.repo or args.repo
    view.scratch.prs = zeno.list { key = "number", text = "title" }
    refresh(view)
    zeno.every("1m", function() refresh(view) end)
  end,

  draw = function(view)
    local on = view.fields.comment_on
    return {
      ui.list {
        id = "prs", source = view.scratch.prs, selected = "selected", empty = "Nothing to review",
        columns = { { width = 6 }, { min = 20 }, { width = 12, drop = 1 } },
        row = function(pr)
          return { { "#" .. pr.number, dim = true }, { pr.title }, { pr.author.login, fg = "cyan" } }
        end,
      },
      on and ui.input {
        id = "comment", field = "draft", prompt = "Comment on #" .. on .. ": ",
        submit = function(view, text)
          view.fields.comment_on, view.fields.draft = nil, ""
          view:task("comment", function()
            gh(view, "comment", tostring(on), "--body", text)
            view:emit("commented", { pr = on })
          end)
        end,
        cancel = function(view) view.fields.comment_on = nil end,
      },
    }
  end,

  keys = {
    r = refresh,
    c = function(view)
      view.fields.comment_on = view.fields.selected
      view.focus = "comment"
    end,
  },

  methods = {
    comment = {
      args = { pr = "int", body = "string" },
      run = function(view, args)
        gh(view, "comment", tostring(args.pr), "--body", args.body)
        view:emit("commented", { pr = args.pr })
      end,
    },
  },
}
