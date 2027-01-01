zeno.action("open", { title = "Open File Browser", pane = "optional" }, function(ctx)
  local pane = ctx.pane or ctx.caller_pane
  local made = zeno.pane.new{
    operation = "open:" .. zeno.now_ms(),
    type = ".browser",
    args = { root = zeno.fs.file(pane and pane.directory or "~") },
    beside = pane,
    split = pane and "right",
    await = true,
  }
  if made.outcome ~= "done" then
    return { exit = 1, stderr = "The file browser did not open: " .. (made.message or made.reason or made.outcome) }
  end
end)
