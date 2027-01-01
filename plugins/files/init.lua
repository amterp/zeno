local opened = 0

zeno.action("open", { title = "Open File Browser", pane = "optional" }, function(ctx)
  opened = opened + 1
  local pane = ctx.pane or ctx.caller_pane
  local directory = pane and pane.directory or ""
  if directory == "" then directory = "~" end
  local made = zeno.pane.new{
    operation = ("open:%d:%d"):format(zeno.now_ms(), opened),
    type = ".browser",
    args = { root = zeno.fs.file(directory) },
    beside = pane,
    split = pane and "right",
    await = true,
  }
  if made.outcome ~= "done" then
    return { exit = 1, stderr = "The file browser did not open: " .. (made.message or made.reason or made.outcome) }
  end
end)
