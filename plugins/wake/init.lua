local readiness_ms = 30 * 60 * 1000
local projected = {}
local wake

local function earlier(a, b)
  if a.data.due_at_ms ~= b.data.due_at_ms then return a.data.due_at_ms < b.data.due_at_ms end
  return a.data.sequence < b.data.sequence
end

local function find(id)
  for _, timer in ipairs(muster.scheduled()) do
    if timer.key == id then return timer end
  end
end

local function local_date(at_ms)
  local at_s = at_ms // 1000
  local offset = os.date("%z", at_s)
  return os.date("%Y-%m-%d %H:%M:%S ", at_s) .. offset:sub(1, 3) .. ":" .. offset:sub(4)
end

local function first_for(pane)
  local first, count = nil, 0
  for _, timer in ipairs(muster.scheduled()) do
    if timer.pane == pane.pane then
      count = count + 1
      if not first or earlier(timer, first) then first = timer end
    end
  end
  return first, count
end

local function publish(pane, first, count, now_ms)
  local old = projected[pane.pane]
  if not first then
    if not old then return end
    local record = pane:delete_record("wake", "pending")
    local drawn = pane:undecorate("pending")
    if record and drawn then projected[pane.pane] = nil else muster.again{ after = "1s" } end
    return
  end
  local due_at_ms = first.data.due_at_ms
  local state = now_ms >= due_at_ms and "waiting" or "scheduled"
  if old and old.count == count and old.next_due_at_ms == due_at_ms and old.state == state then return end
  local shape = { count = count, next_due_at_ms = due_at_ms, state = state }
  local badge = state == "waiting" and "Wake waiting" or ("Wake " .. os.date("%H:%M:%S", due_at_ms // 1000))
  if count > 1 then badge = badge .. " +" .. (count - 1) end
  local record = pane:set_record("wake", "pending", shape)
  local drawn = pane:decorate("pending", { kind = "badge", text = badge, tone = "info" })
  if record and drawn then projected[pane.pane] = shape else muster.again{ after = "1s" } end
end

local function keep(timer)
  timer.data.typing = nil
  local saved, why = muster.schedule{
    key = timer.key, pane = timer.pane, at_ms = math.maxinteger, data = timer.data,
  }
  if not saved then error("could not keep wake " .. timer.key .. " scheduled: " .. tostring(why)) end
end

-- Keep the row after the due event. The watch removes it when the wake finishes.
muster.on("timer", function(ev)
  local timer = find(ev.key)
  if timer then keep(timer) end
end)

local function operation(timer)
  local again = timer.data.again
  return again and (timer.key .. "#" .. again) or timer.key
end

local function finish(timer, why)
  muster.unschedule(timer.key)
  -- If the save fails, the row comes back and the same ending can remove it.
  muster.again{ after = "1s" }
  local id, target = timer.key, timer.pane
  muster.after("1ms", function()
    if find(id) then return end
    if why then
      ui.banner{
        body = "Scheduled wake `" .. id .. "` did not run (" .. why .. ").",
        about = target, operation = "notice:" .. id,
      }
    end
    wake:run(target)
  end)
end

local function can_retry(line)
  return line.reason == "pending" or line.reason == "no_agent" or line.reason == "rate_limited"
    or line.reason == "no_pane" or line.guard == "pending"
    or (not line.submission and line.reason ~= "guard")
end

local function failure(line)
  if line.guard == "session" then return "its session changed" end
  if line.reason == "not_ready" then return "the agent did not become ready" end
  return line.reason or line.outcome
end

local function terminal(line)
  if not line or not line.outcome then return false end
  if line.outcome == "done" or line.outcome == "cancelled" then return true end
  if line.outcome == "unknown" or line.reason == "restarted" or can_retry(line) then return false end
  return true, failure(line)
end

local function judge(pane)
  local timer, count = first_for(pane)
  local now_ms = muster.now_ms()
  publish(pane, timer, count, now_ms)
  if not timer or timer.data.due_at_ms > now_ms then return end

  local data, name = timer.data, operation(timer)
  local known = pane:intent(name)
  local ended, why = terminal(known)
  if ended then return finish(timer, why) end
  local remaining_ms = (data.deadline_ms or now_ms) - now_ms
  local in_flight = known and not known.outcome
  if not in_flight then
    local unknown = known and known.outcome == "unknown"
    local restarted = known and known.reason == "restarted"
    local restored = data.daemon_instance ~= pane.source.instance
      or data.reopened_after ~= pane.reopened_after
    if not data.deadline_ms or restored or (unknown and remaining_ms <= 0) then
      data.deadline_ms = now_ms + readiness_ms
      data.daemon_instance = pane.source.instance
      data.reopened_after = pane.reopened_after
      keep(timer)
      muster.again{ after = "1s" }
      local id, target, deadline_ms = timer.key, pane.pane, data.deadline_ms
      local daemon_instance, reopened_after = data.daemon_instance, data.reopened_after
      muster.after("1ms", function()
        local saved = find(id)
        if saved and saved.data.deadline_ms == deadline_ms
          and saved.data.daemon_instance == daemon_instance and saved.data.reopened_after == reopened_after
        then wake:run(target) end
      end)
      return
    end
    if remaining_ms <= 0 then return finish(timer, "the agent did not become ready") end
    -- A no_answer repeat can still recover the actor's last answer under this use.
    if (unknown and known.reason ~= "no_answer") or restarted then pane:forget(name) end
  end

  if remaining_ms > 0 then muster.again{ at_ms = data.deadline_ms } end
  -- A repeat after reload subscribes the new watch to the try's ending.
  local line = pane:type(data.prompt, {
    operation = name, retry_after = "30s", give_up_after = math.max(remaining_ms, 1) .. "ms",
    expect = data.session and { session = data.session } or nil,
  })
  ended, why = terminal(line)
  if ended then finish(timer, why) end
end

wake = muster.watch_panes({ "timer", "pane.harness", "pane.session", "pane.state" }, { owned = true }, judge)
muster.on("pane.closed", function(ev) projected[ev.pane] = nil end)

-- A line can finish after its pane has closed and the pane's watch is gone.
muster.watch({ "intent.ended", "pane.closed" }, function()
  for _, timer in ipairs(muster.scheduled()) do
    if timer.data.deadline_ms and not muster.pane(timer.pane) then
      local known = muster.intent(operation(timer))
      local ended, why = terminal(known)
      if ended then
        finish(timer, why)
      elseif known and known.reason == "no_answer" then
        -- The line's real ending may be recorded after the pane closes, with no event.
        muster.again{ after = "30s" }
      end
    end
  end
end)

local function after_schedule(pane)
  muster.after("1ms", function() wake:run(pane) end)
end

local function usage(message)
  return { stderr = message, exit = 2 }
end

local function schedule(ctx)
  local flags = ctx.flags
  local now_ms = muster.now_ms()
  local delay_ms = flags["in"]
  if (delay_ms == nil) == (flags.at == nil) then return usage("Give one of --in and --at.") end
  if delay_ms and (delay_ms <= 0 or delay_ms > math.maxinteger - now_ms) then
    return usage("--in needs a positive duration that fits on the clock.")
  end
  local prompt = flags.prompt
  if not prompt:match("%S") or #prompt > 512 then return usage("A wake prompt needs 1 to 512 bytes.") end
  for _, code in utf8.codes(prompt) do
    if code < 32 or (code >= 127 and code <= 159) then
      return usage("A wake prompt needs one line without control characters.")
    end
  end
  local pane = ctx.pane or muster.pane(flags.pane)
  if not pane or not pane.owned then return usage("Name a pane owned by this daemon.") end
  if not pane.harness then return usage("The pane has no agent Muster recognizes.") end
  local session = flags["same-session"] and pane.session or nil
  if flags["same-session"] and not session then return usage("The agent has yet to report its session.") end

  local panes = {}
  local count = 0
  for _, timer in ipairs(muster.scheduled()) do
    if not panes[timer.pane] then
      count = count + 1
      panes[timer.pane] = true
    end
  end
  if count >= 256 and not panes[pane.pane] then return usage("This daemon has wakes for 256 panes.") end

  local due_at_ms = flags.at or (now_ms + delay_ms)
  local sequence = (muster.store:get("sequence") or 0) + 1
  local stored, why = muster.store:set("sequence", sequence)
  if not stored then return { stderr = "Could not allocate a wake id (" .. tostring(why) .. ").", exit = 1 } end
  local id = pane.pane .. ":" .. sequence
  local data = { prompt = prompt, session = session, sequence = sequence, due_at_ms = due_at_ms }
  local saved, schedule_error = muster.schedule{ key = id, pane = pane.pane, at_ms = due_at_ms, data = data }
  if not saved then return { stderr = "Could not schedule the wake (" .. tostring(schedule_error) .. ").", exit = 1 } end
  after_schedule(pane.pane)
  local due = local_date(due_at_ms)
  return {
    text = "Wake " .. id .. " scheduled for " .. due .. " on " .. muster.machine.name .. ".",
    json = { id = id, pane = pane.pane, due_at_ms = due_at_ms, due = due, machine = muster.machine.name },
  }
end

local function list(ctx)
  local lines = { "Pending wakes on " .. muster.machine.name }
  local rows = {}
  local timers = muster.scheduled()
  table.sort(timers, earlier)
  for _, timer in ipairs(timers) do
    if not ctx.flags.pane or timer.pane == ctx.flags.pane then
      local pane = muster.pane(timer.pane)
      local state = not pane and "closed"
        or (timer.data.due_at_ms <= muster.now_ms() and "waiting" or "scheduled")
      local due = local_date(timer.data.due_at_ms)
      lines[#lines + 1] = table.concat(
        { timer.key, pane and pane.callsign or timer.pane, due, state, timer.data.prompt }, "  ")
      rows[#rows + 1] = {
        id = timer.key, pane = timer.pane, state = state,
        due_at_ms = timer.data.due_at_ms, due = due, prompt = timer.data.prompt,
      }
    end
  end
  if #rows == 0 then lines[#lines + 1] = "No pending wakes." end
  return { text = table.concat(lines, "\n"), json = { machine = muster.machine.name, wakes = rows } }
end

local function cancel(ctx)
  local id = ctx.args.id
  local timer = find(id)
  if not timer or (ctx.flags.pane and timer.pane ~= ctx.flags.pane) then
    return usage("No pending wake " .. id .. " on this daemon.")
  end
  local known = muster.intent(operation(timer))
  local may_have_run = known ~= nil and known.submission ~= nil
  muster.unschedule(id)
  muster.after("1ms", function()
    if find(id) then return end
    if may_have_run then muster.cancel(operation(timer)) end
    wake:run(timer.pane)
  end)
  return {
    text = may_have_run and ("Cancellation requested for wake " .. id .. ". It may already have run.")
      or ("Cancelled wake " .. id .. "."),
    json = { id = id, delivery_may_have_started = may_have_run },
  }
end

local pane_flag = { type = "pane", help = "Select a pane and its owning daemon" }
muster.command("wake", {
  summary = "Schedule a prompt to wake an agent",
  flags = {
    ["in"] = { type = "duration", help = "Delay from now, such as 20m" },
    at = { type = "time", help = "Next HH:MM in the pane's daemon time zone" },
    prompt = { type = "string", required = true, help = "One line for the agent" },
    pane = { type = "pane", default = "current", help = pane_flag.help },
    ["same-session"] = { type = "bool", help = "Wake only the current harness session" },
  },
  subcommands = {
    list = { summary = "List pending wakes", flags = { pane = pane_flag }, run = list },
    cancel = {
      summary = "Cancel a pending wake",
      flags = { pane = pane_flag },
      args = { { name = "id", type = "string", required = true } },
      run = cancel,
    },
  },
  run = schedule,
})
