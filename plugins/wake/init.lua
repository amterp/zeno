local readiness_ms = 30 * 60 * 1000
local backstop_ms = readiness_ms + 60 * 1000
local retry_ms = 30 * 1000
local in_flight = {}
local completing = {}
local projected = {}
local refresh_queued = false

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

local function refresh(reset)
  local pending = {}
  for _, timer in ipairs(muster.scheduled()) do
    local held = pending[timer.pane]
    if not held then
      held = { count = 0, first = timer }
      pending[timer.pane] = held
    end
    held.count = held.count + 1
    if earlier(timer, held.first) then held.first = timer end
  end
  local retry = false
  for _, pane in ipairs(muster.panes{ owned = true }) do
    local held = pending[pane.id]
    local old = projected[pane.id]
    if held then
      local first = held.first
      local due_at_ms = first.data.due_at_ms
      local state = due_at_ms <= muster.now_ms() and "waiting" or "scheduled"
      if reset or not old or old.count ~= held.count or old.next_due_at_ms ~= due_at_ms
        or old.state ~= state
      then
        local shape = { count = held.count, next_due_at_ms = due_at_ms, state = state }
        local badge = state == "waiting" and "Wake waiting"
          or ("Wake " .. os.date("%H:%M:%S", due_at_ms // 1000))
        if held.count > 1 then badge = badge .. " +" .. (held.count - 1) end
        local record = pane:set_record("wake", "pending", shape)
        local drawn = pane:decorate("pending", { kind = "badge", text = badge, tone = "info" })
        if record and drawn then projected[pane.id] = shape else retry = true end
      end
    elseif reset or old then
      pane:undecorate("pending")
      if old then
        if pane:delete_record("wake", "pending") then projected[pane.id] = nil else retry = true end
      end
    end
  end
  if retry and not refresh_queued then
    refresh_queued = true
    muster.after("1s", function()
      refresh_queued = false
      refresh()
    end)
  end
end

local function refresh_after_save()
  if refresh_queued then return end
  refresh_queued = true
  muster.after("1ms", function()
    refresh_queued = false
    refresh()
  end)
end

local function reschedule(timer, at_ms)
  local saved, why = muster.schedule{ key = timer.key, pane = timer.pane, at_ms = at_ms, data = timer.data }
  if not saved then error("could not keep wake " .. timer.key .. " scheduled: " .. tostring(why)) end
  refresh_after_save()
end

-- A wake is one operation, until a try of it is cut off partway. A wake is wanted at least once,
-- and that operation is never tried again, so the next try goes out under another name.
local function operation(timer)
  local again = timer.data.again
  return again and (timer.key .. "#" .. again) or timer.key
end

local function finish(timer, why)
  local id = timer.key
  in_flight[id] = nil
  if completing[id] then return end
  completing[id] = true
  local function remove()
    muster.unschedule(id)
    muster.after("1ms", function()
      if find(id) then
        muster.after("1s", remove)
        return
      end
      completing[id] = nil
      refresh()
      if why then
        muster.tell_person{
          retry_after = "0s",
          body = "Scheduled wake `" .. id .. "` did not run (" .. why .. ").",
          about = timer.pane,
          operation = "notice:" .. id,
        }
      end
    end)
  end
  remove()
end

local function try_again(timer, why)
  local elapsed = timer.data.deadline_ms and muster.now_ms() >= timer.data.deadline_ms
  if elapsed then return finish(timer, why) end
  timer.data.typing = nil
  local next_at_ms = muster.now_ms() + retry_ms
  reschedule(timer, math.min(next_at_ms, timer.data.deadline_ms or next_at_ms))
end

-- What became of a wake's line: an `intent.ended`, or a call that came back already ended.
local function ended(timer, ev)
  in_flight[timer.key] = nil
  if ev.outcome == "done" or ev.outcome == "cancelled" then
    finish(timer)
  elseif ev.reason == "no_pane" and not muster.pane(timer.pane) then
    -- The saved backstop follows a closed pane to reopen or expiry.
    return
  elseif ev.reason == "interrupted" then
    timer.data.again = (timer.data.again or 0) + 1
    try_again(timer, ev.reason)
  elseif ev.reason == "pending" or ev.reason == "no_agent" or ev.reason == "rate_limited"
    or ev.reason == "no_answer" or ev.reason == "restarted" or not ev.submission
  then
    try_again(timer, ev.reason or ev.outcome)
  else
    finish(timer, ev.guard == "session" and "its session changed" or ev.reason or ev.outcome)
  end
end

local function fire(ev)
  local timer = find(ev.key)
  if not timer then return end
  local now_ms = muster.now_ms()
  if completing[timer.key] then
    return reschedule(timer, now_ms + retry_ms)
  end
  for _, other in ipairs(muster.scheduled()) do
    if other.pane == timer.pane and earlier(other, timer) then
      return try_again(timer, "another wake is still waiting")
    end
  end
  local data = timer.data
  if data.typing or not data.deadline_ms then
    data.deadline_ms = now_ms + readiness_ms
  end
  if data.deadline_ms <= now_ms then return finish(timer, "the agent did not become ready") end
  data.typing = true
  local backstop_at_ms = now_ms + backstop_ms
  reschedule(timer, backstop_at_ms)
  -- The ready line lives in memory. Save its backstop before handing a prompt to the typist.
  muster.after("1ms", function()
    local held = find(timer.key)
    if not held or held.at_ms ~= backstop_at_ms or not held.data.typing then return end
    local pane = muster.pane(timer.pane)
    if not pane then return end
    local remaining_ms = data.deadline_ms - muster.now_ms()
    if remaining_ms <= 0 then return finish(timer, "the agent did not become ready") end
    local line = pane:type_when_ready(data.prompt, {
      retry_after = "0s",
      operation = operation(timer), give_up_after = remaining_ms .. "ms",
      expect = data.session and { session = data.session } or nil,
    })
    if line.outcome then
      ended(timer, line)
    else
      in_flight[timer.key] = line.submission
    end
  end)
end

muster.on("timer", fire)
local function restore_line(timer)
  if timer.data.typing and not in_flight[timer.key] and muster.pane(timer.pane) then
    reschedule(timer, muster.now_ms())
  end
end

muster.on("daemon.started", function()
  for _, timer in ipairs(muster.scheduled()) do restore_line(timer) end
  refresh(true)
end)
muster.on("resync", function() refresh(true) end)
muster.on("pane.opened", function(ev)
  projected[ev.pane] = nil
  for _, timer in ipairs(muster.scheduled()) do
    if timer.pane == ev.pane then restore_line(timer) end
  end
  refresh_after_save()
end)
muster.on("pane.closed", function(ev) projected[ev.pane] = nil end)

muster.on("intent.ended", function(ev)
  for id, submission in pairs(in_flight) do
    if submission == ev.submission then
      local timer = find(id)
      if timer then ended(timer, ev) else in_flight[id] = nil end
      return
    end
  end
end)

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
  if count >= 256 and not panes[pane.id] then return usage("This daemon has wakes for 256 panes.") end

  local due_at_ms = flags.at or (now_ms + delay_ms)
  local sequence = (muster.store:get("sequence") or 0) + 1
  local stored, why = muster.store:set("sequence", sequence)
  if not stored then return { stderr = "Could not allocate a wake id (" .. tostring(why) .. ").", exit = 1 } end
  local id = pane.id .. ":" .. sequence
  local data = { prompt = prompt, session = session, sequence = sequence, due_at_ms = due_at_ms }
  local saved, schedule_error = muster.schedule{ key = id, pane = pane.id, at_ms = due_at_ms, data = data }
  if not saved then return { stderr = "Could not schedule the wake (" .. tostring(schedule_error) .. ").", exit = 1 } end
  refresh_after_save()
  local due = local_date(due_at_ms)
  return {
    text = "Wake " .. id .. " scheduled for " .. due .. " on " .. muster.machine.name .. ".",
    json = { id = id, pane = pane.id, due_at_ms = due_at_ms, due = due, machine = muster.machine.name },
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
      lines[#lines + 1] = table.concat({ timer.key, pane and pane.callsign or timer.pane, due, state }, "  ")
      rows[#rows + 1] = {
        id = timer.key, pane = timer.pane, state = state,
        due_at_ms = timer.data.due_at_ms, due = due,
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
  muster.unschedule(id)
  refresh_after_save()
  if timer.data.typing then
    muster.after("1ms", function()
      if find(id) then return end
      local pane = muster.pane(timer.pane)
      if pane then pane:cancel(operation(timer)) end
      in_flight[id] = nil
    end)
  end
  return {
    text = timer.data.typing and ("Cancellation requested for wake " .. id .. ". It may already have run.")
      or ("Cancelled wake " .. id .. "."),
    json = { id = id, delivery_may_have_started = timer.data.typing == true },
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
