local function parse(ctx)
  local flags = ctx.flags
  if flags.every then return end
  if not flags.cmd then
    if flags["on-line"] or flags.once or flags.throttle or flags.match then
      return nil, "stream options require --cmd <shell-command>"
    end
    return
  end
  if flags.cmd == "" then return nil, "--cmd requires a nonempty shell command" end
  if not (flags["on-line"] or flags.match or flags.once) then
    return nil, "--cmd requires --on-line, --match, or --once"
  end
  return {
    cmd = flags.cmd, cwd = ctx.cwd, match = flags.match, once = flags.once,
    throttle_ms = flags.throttle, description = flags.cmd,
  }
end

local function discard_oldest(stream)
  local line = stream.lines[stream.first]
  stream.lines[stream.first] = nil
  stream.first = stream.first + 1
  stream.bytes = stream.bytes - (#line + 1)
  stream.dropped = stream.dropped + 1
end

local function trim(stream, config)
  while stream.first <= stream.last and (
    stream.last - stream.first + 1 > config.stream_buffer_lines or stream.bytes > config.stream_max_bytes
  ) do
    discard_oldest(stream)
  end
end

local function append(stream, batch)
  stream.dropped = stream.dropped + batch.dropped
  stream.truncated = stream.truncated or batch.truncated
  for _, line in ipairs(batch.lines) do
    stream.last = stream.last + 1
    stream.lines[stream.last] = line
    stream.bytes = stream.bytes + #line + 1
  end
  trim(stream, muster.config)
end

local function drain(stream)
  local lines = {}
  if stream.dropped > 0 then
    lines[1] = "[+" .. stream.dropped .. " earlier matching lines dropped]"
  end
  if stream.truncated then lines[#lines + 1] = "[output clipped]" end
  for index = stream.first, stream.last do
    lines[#lines + 1] = stream.lines[index]
  end
  stream.lines, stream.first, stream.last = {}, 1, 0
  stream.bytes, stream.dropped, stream.truncated = 0, 0, false
  return table.concat(lines, "\n")
end

local function output_waiting(stream)
  return stream.first <= stream.last or stream.dropped > 0 or stream.truncated
end

local function held_unread(wake, sent)
  for _, held in ipairs(muster.holding{ pane = wake, own = true }) do
    if not sent.group or (held.group == sent.group and held.first <= sent.entry) then return true end
  end
  return false
end

local function stop_child(stream)
  if stream.handle then stream.handle:stop() end
  stream.handle = nil
end

local function stop_timer(stream)
  if stream.timer then stream.timer:cancel() end
  stream.timer = nil
end

local function exit_reason(result)
  if result.exit_code then return "exited with status " .. result.exit_code end
  if result.signal then return "exited on signal " .. result.signal end
  return "ended"
end

return function(ops)
  local running = {}
  local daemon = muster.machine.daemon

  local function new_stream(watch, part)
    local stream = {
      watch = watch, details = part.details, lines = {}, first = 1, last = 0, bytes = 0,
      dropped = 0, truncated = false, sequence = watch.stream_sequence or 0,
      last_wake_at_ms = watch.last_wake_at_ms,
    }
    running[watch.id] = stream
    return stream
  end

  local function flush(stream)
    stop_timer(stream)
    local watch = stream.watch
    if not stream.ended and not output_waiting(stream) then return end
    if stream.sent then
      local sent = stream.sent
      if not sent.outcome then return end
      if sent.outcome == "done" and not (sent.group or sent.recovered) then return end
      if held_unread(watch.wake, sent) then return end
      stream.sent = nil
    end
    if stream.last_wake_at_ms then
      local interval_ms = stream.details.throttle_ms or muster.config.stream_min_interval_ms
      local due_ms = stream.last_wake_at_ms + math.min(interval_ms, math.maxinteger - stream.last_wake_at_ms)
      if muster.now_ms() < due_ms then
        stream.timer = muster.at(due_ms, function() flush(stream) end)
        return
      end
    end

    trim(stream, muster.config)
    local body = ops.readable_output(drain(stream))
    if body ~= "" then body = "\n" .. body end
    stream.last_wake_at_ms = muster.now_ms()
    if stream.ended then
      running[watch.id] = nil
      ops.terminal_post(watch, "watch " .. watch.id .. " " .. watch.reason .. body)
    else
      stream.sequence = stream.sequence + 1
      local operation = watch.id .. ":wake:" .. stream.sequence
      watch.stream_sequence, watch.last_wake_at_ms = stream.sequence, stream.last_wake_at_ms
      watch.stream_group, watch.stream_entry = nil, nil
      ops.persist(watch)
      local heading = "watch " .. watch.id .. " output #" .. stream.sequence .. " [" .. daemon .. "]"
      ops.run_action(watch, "output", stream.sequence)
      if watch.notify then ops.notify(watch, heading .. body, operation .. ":banner") end
      if watch.wake then
        local intent = ops.post(watch, heading .. body, operation)
        stream.sent = { outcome = intent and intent.outcome or (not intent and "refused") }
      end
    end
  end

  local function refresh(ev)
    local held = ev.holding
    for _, stream in pairs(running) do
      local watch = stream.watch
      local sent = stream.sent
      if sent and not sent.group then
        local local_wake = not watch.wake_daemon or watch.wake_daemon == daemon
        local came_back = ev.kind == "machine.changed" and ev.state == "current"
          and ev.daemon == watch.wake_daemon
        local own_holding = held and held.pane == watch.wake and not held.revision
        if (ev.kind == "resync" and (local_wake or sent.outcome == "done"))
          or (sent.outcome == "done" and (came_back or own_holding)) then
          sent.recovered = true
        end
      end
      if not held or not held.pane or held.pane == watch.wake then flush(stream) end
    end
  end

  muster.on({ "msg.holding", "msg.read", "resync", "config.changed", "machine.changed" }, { scope = "all" }, refresh)

  muster.on("msg.posted", { scope = "all" }, function(ev)
    local entry = ev.entry
    if not entry or not entry.post or entry.post.via_plugin ~= "watch" then return end
    local heading = entry.post.body:match("^[^\n]+")
    if not heading then return end
    local id, sequence, from = heading:match("^watch (w_%d+) output #(%d+) %[(.+)%]$")
    if from ~= daemon then return end
    local stream = running[id]
    if not stream or not stream.sent or tonumber(sequence) ~= stream.sequence then return end
    stream.sent.group, stream.sent.entry = ev.group, entry.number
    stream.watch.stream_group, stream.watch.stream_entry = ev.group, entry.number
    ops.persist(stream.watch)
    flush(stream)
  end)

  muster.on("intent.ended", function(ev)
    local id, sequence = ev.operation:match("^(w_%d+):wake:(%d+)$")
    local stream = running[id]
    if not stream or not stream.sent or tonumber(sequence) ~= stream.sequence then return end
    stream.sent.outcome = ev.outcome
    flush(stream)
  end)

  return {
    parse = parse,
    start = function(watch, part)
      local stream = new_stream(watch, part)
      local details = part.details
      local opts = ops.command_options(details)
      opts.await = true
      opts.on_lines = function(batch)
        append(stream, batch)
        if details.once then
          local note
          if watch.condition ~= "stream" then
            local text = ops.readable_output(drain(stream))
            if text ~= "" then note = "\n" .. text end
          end
          ops.matched(watch, part, note)
        else
          flush(stream)
        end
      end
      opts.on_exit = function(result)
        stream.handle = nil
        if watch.condition ~= "stream" and not part.satisfied then
          local reason = result.reason == "handoff" and "stopped during daemon handoff"
            or result.error or exit_reason(result)
          ops.finish(watch, "failed", "failed: command " .. reason .. " before matching")
        elseif result.reason == "handoff" then
          ops.finish(watch, "done", "stopped during daemon handoff")
        elseif result.reason == "error" then
          ops.finish(watch, "failed", "failed: " .. (result.error or "stream error"))
        else
          ops.finish(watch, "done", exit_reason(result))
        end
      end
      local handle, err = muster.spawn(ops.command_argv(details), opts)
      if not handle then return "could not start " .. details.cmd .. " (" .. (err.error or err.reason) .. ")" end
      if running[watch.id] ~= stream then handle:stop() return end
      stream.handle = handle
    end,
    recover = function(watch, part)
      local stream = new_stream(watch, part)
      if watch.wake and stream.sequence > 0 then
        local last = muster.intent(watch.id .. ":wake:" .. stream.sequence)
        stream.sent = {
          outcome = last and last.outcome or (not last and "done"),
          group = watch.stream_group,
          entry = watch.stream_entry,
          recovered = true,
        }
      end
    end,
    stop = function(watch)
      local stream = running[watch.id]
      if not stream then return end
      stop_child(stream)
      stop_timer(stream)
      running[watch.id] = nil
    end,
    finish = function(watch)
      local stream = running[watch.id]
      if not stream then return false end
      stop_child(stream)
      stream.ended = true
      flush(stream)
      return true
    end,
  }
end
