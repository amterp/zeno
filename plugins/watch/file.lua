local function path_at_add(ctx, path)
  if path == "" or path:find("\0", 1, true) then return nil end
  local home = muster.machine.home
  if path == "~" or path:sub(1, 2) == "~/" then
    path = home .. path:sub(2)
  elseif path:sub(1, 1) ~= "/" then
    local caller = ctx.caller_pane or ctx.pane
    local pane = caller and muster.pane(caller)
    local cwd = ctx.cwd
    if not cwd or cwd == "" then cwd = pane and pane.directory end
    if not cwd or cwd == "" then cwd = home end
    path = cwd .. "/" .. path
  end
  if path:sub(1, 1) ~= "/" then return nil end
  local components = {}
  for component in path:gmatch("[^/]+") do
    if component == ".." then
      components[#components] = nil
    elseif component ~= "." then
      components[#components + 1] = component
    end
  end
  return "/" .. table.concat(components, "/")
end

return function(ops)
  local pending = {}
  local timer

  local function disarm()
    if timer then timer:cancel() end
    timer = nil
  end

  local function check(watch)
    if ops.expire(watch) then return end
    local ready, changed = true, false
    for _, file in ipairs(watch.details.files) do
      if not file.matched then
        local stat = muster.fs.stat(file.path)
        if not stat.ok then
          ops.finish(watch, "failed", "failed: could not stat " .. file.path .. " (" .. stat.reason .. ")")
          return
        end
        if stat.exists and (not file.exists or stat.modified_at_ms ~= file.modified_at_ms
          or stat.size_bytes ~= file.size_bytes) then
          file.matched, changed = true, true
        end
      end
      ready = ready and file.matched
    end
    if ready then
      ops.finish(watch, "done", "matched " .. watch.details.description)
    elseif changed then
      ops.persist(watch)
    end
  end

  local function arm()
    if timer or not next(pending) then return end
    local interval_ms = math.max(1, muster.config.file_poll_interval_ms)
    timer = muster.at(ops.after_ms(interval_ms), function()
      for _, watch in pairs(pending) do check(watch) end
      timer = nil
      arm()
    end)
  end

  muster.on("config.changed", function()
    disarm()
    arm()
  end)

  return {
    parse = function(ctx)
      local flags = ctx.flags
      if #flags.file == 0 then return end
      if flags.pid or #flags.pane > 0 or flags.cmd or flags.every or flags.match
        or flags["on-line"] or flags.once or flags.throttle then
        return nil, "--file cannot be combined with another condition"
      end
      local files, paths, seen = {}, {}, {}
      for _, name in ipairs(flags.file) do
        local path = path_at_add(ctx, name)
        if not path then return nil, "--file requires a valid path" end
        if not seen[path] then
          local stat = muster.fs.stat(path)
          if not stat.ok then return nil, "could not stat " .. path .. " (" .. stat.reason .. ")" end
          files[#files + 1] = {
            path = path, exists = stat.exists, size_bytes = stat.size_bytes,
            modified_at_ms = stat.modified_at_ms,
          }
          paths[#paths + 1], seen[path] = path, true
        end
      end
      return { files = files, description = "file " .. table.concat(paths, ", ") }
    end,
    start = function(watch)
      pending[watch.id] = watch
      arm()
    end,
    stop = function(watch)
      pending[watch.id] = nil
      if not next(pending) then disarm() end
    end,
  }
end
