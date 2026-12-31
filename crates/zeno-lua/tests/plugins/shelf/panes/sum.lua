return {
  content = "shell",
  args = { sum = "string" },
  run = function(args)
    if args.sum == "" then error("Give a sum.", 0) end
    return "echo $((" .. args.sum .. "))"
  end,
  open = function() end,
}
