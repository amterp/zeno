local function show(view, url)
  if url == view.scratch.url then return end
  view.scratch.url = url
  zeno.canvas.write(view.pane, { kind = "url", url = url, daemon = view.fields.directory.daemon })
end

return {
  content = "web",

  title = function(view) return "preview " .. view.fields.directory.path:match("[^/]+$") end,

  args = { directory = "file" },

  fields = { directory = { type = "file" } },

  open = function(view, args)
    view.fields.directory = view.fields.directory or args.directory
    if not zeno.pane(view.pane).canvas then
      zeno.canvas.write(view.pane, { kind = "markdown", body = "Starting the server" })
    end
    zeno.spawn({ "npm", "run", "dev" }, {
      cwd = view.fields.directory,
      on_lines = function(batch)
        for _, line in ipairs(batch.lines) do
          local url = line:match("http://localhost:%d+%S*")
          if url then show(view, url) end
        end
      end,
    })
  end,
}
