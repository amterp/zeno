local EXEC_TIMEOUT_MS = 300000

return function(watches, notify)
  local recorded_at_load = {}
  for id, watch in pairs(watches) do
    if watch.action then recorded_at_load[id] = watch.action.launched end
  end

  local function failed(watch, key, why)
    notify(watch, "watch " .. watch.id .. " action " .. why, key .. ":failed")
  end

  muster.on("timer", function(ev)
    local id, number = ev.key:match("^(w_%d+):action:(%d+)$")
    local watch = watches[id]
    if not watch or ev.attempt ~= 1 or tonumber(number) <= (recorded_at_load[id] or 0) then return end
    local action = watch.action
    local admitted = muster.exec(action.argv, {
      cwd = action.cwd,
      env = { MUSTER_WATCH_ID = id, MUSTER_WATCH_EVENT = ev.data.event },
      max_output_bytes = 0,
      timeout_ms = EXEC_TIMEOUT_MS,
      on_exit = function(result)
        if result.ok then return end
        local reason = result.timed_out and "timed out"
          or result.exit_code and "exited with status " .. result.exit_code
          or result.signal and "exited on signal " .. result.signal
          or "could not run"
        failed(watch, ev.key, reason)
      end,
    })
    if not admitted.ok then
      local reason = admitted.reason == "exec_limit" and "could not start (exec limit reached)" or "could not start"
      failed(watch, ev.key, reason)
    end
  end)

  return function(watch, event, number)
    local action = watch.action
    if not action or number <= (action.launched or 0) then return end
    local key = watch.id .. ":action:" .. number
    local previous = action.launched
    action.launched = number
    local saved = muster.store:set(watch.id, watch)
    if not saved then
      action.launched = previous
      failed(watch, key, "could not record its launch")
      return
    end
    -- A durable timer saves the launch record before its next handler can call exec.
    local scheduled = muster.schedule{ key = key, at_ms = muster.now_ms(), data = { event = event } }
    if not scheduled then failed(watch, key, "could not schedule its launch") end
  end
end
