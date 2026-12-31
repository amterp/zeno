return {
  content = "shell",

  fields = { bookmarks = { type = "list", of = "file", default = {} } },

  events = { bookmarked = { file = "file" } },

  keys = {
    ["cmd+j"] = function(view)
      local here = zeno.fs.file(zeno.pane(view.pane).directory)
      local all = { here }
      for _, file in ipairs(view.fields.bookmarks) do all[#all + 1] = file end
      view.fields.bookmarks = all
      view:emit("bookmarked", { file = here })
    end,
  },

  methods = {
    bookmarks = { run = function(view) return view.fields.bookmarks end },
  },
}
