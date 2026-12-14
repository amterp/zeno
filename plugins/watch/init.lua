local watches = {}
local conditions = {}
local condition_order = { "pane", "pid", "file", "every", "stream" }
local badges = {}
local pane_watches = {}
local pid_handles = {}
local poll_timers = {}
local timeout_timers = {}
local link_timers = {}
local retention_timers = {}
local run_action
local POLL_OUTPUT_BYTES = 4096
local RETENTION_MS = 3600000

local function refuse(reason)
  return { exit = 1, stderr = reason }
end

local function after_ms(delay_ms)
  local now_ms = muster.now_ms()
  return now_ms + math.min(delay_ms, math.maxinteger - now_ms)
end

local function duration_text(ms)
  if ms == 0 then return "0ms" end
  if ms % 3600000 == 0 then return (ms // 3600000) .. "h" end
  if ms % 60000 == 0 then return (ms // 60000) .. "m" end
  if ms % 1000 == 0 then return (ms // 1000) .. "s" end
  return ms .. "ms"
end

local function cancel_timer(timers, id)
  if timers[id] then timers[id]:cancel() end
  timers[id] = nil
end

local function pane_name(pane)
  return pane.callsign or pane.name or pane.pane
end

local function lookup_pane(ref)
  local named = muster.pane(ref)
  if named then return named end
  local name, machine = ref:match("^(.+)@([^@]+)$")
  local daemon
  if machine then
    for _, linked in ipairs(muster.machines()) do
      if linked.name == machine then daemon = linked.daemon break end
    end
    if not daemon then return end
  end
  local found
  for _, pane in ipairs(muster.panes()) do
    if pane.name == (name or ref) and (not daemon or pane.source.daemon == daemon) then
      if found then return end
      found = pane
    end
  end
  return found
end

local function active(watch)
  return watch.state == "armed"
end

local function persist(watch)
  local saved, reason = muster.store:set(watch.id, watch)
  if not saved then
    if not active(watch) then muster.store:delete(watch.id) end
    muster.log.warn("watch.save_failed", { watch = watch.id, reason = reason })
  end
  return saved, reason
end

local function selected(owner, only_active)
  local found = {}
  for _, watch in pairs(watches) do
    if (not owner or watch.owner == owner) and (not only_active or active(watch)) then
      found[#found + 1] = watch
    end
  end
  table.sort(found, function(left, right) return left.number < right.number end)
  return found
end

local function badge(owner)
  local pane = owner and muster.pane(owner)
  if not pane then return end
  local count = #selected(owner, true)
  if count == badges[owner] then return end
  if count == 0 and badges[owner] then
    pane:undecorate("watch")
  elseif count > 0 then
    pane:decorate("watch", { kind = "badge", text = count == 1 and "Watch" or "Watch " .. count })
  end
  badges[owner] = count > 0 and count or nil
end

local function clear(watch)
  watches[watch.id] = nil
  muster.store:delete(watch.id)
  cancel_timer(timeout_timers, watch.id)
  cancel_timer(retention_timers, watch.id)
  for _, part in ipairs(watch.conditions) do conditions[part.kind].stop(watch, part) end
  badge(watch.owner)
end

local function retain_until(watch, at_ms)
  cancel_timer(retention_timers, watch.id)
  watch.retain_until_ms = at_ms
  if at_ms <= muster.now_ms() then
    clear(watch)
  else
    retention_timers[watch.id] = muster.at(at_ms, function() clear(watch) end)
  end
end

local function post(watch, body, operation)
  return muster.post{
    to = watch.wake, about = watch.wake,
    body = body, operation = operation, delivery = "now", no_reply = true, await = false, retry_after = "0s",
  }
end

local function notify(watch, body, operation)
  return ui.banner{
    about = watch.owner or watch.wake, body = body, operation = operation,
    delivery = "now", no_reply = true, await = false, retry_after = "0s",
  }
end

local terminal_deliveries = {
  { enabled = "wake", sent = "notice_sent", suffix = ":ended", send = post },
  { enabled = "notify", sent = "banner_sent", suffix = ":banner:ended", send = notify },
}

local function terminal_delivery(watch, body, delivery)
  local operation = watch.id .. delivery.suffix
  local previous = muster.intent(operation)
  if previous and previous.outcome == "done" then
    watch[delivery.sent] = true
    persist(watch)
  elseif not previous or previous.outcome then
    delivery.send(watch, body, operation)
  end
end

local function delivers(watch, delivery)
  return watch[delivery.enabled] or (delivery.enabled == "notify" and watch.action and not watch.wake
    and (watch.state == "failed" or watch.state == "timed_out"))
end

local function terminal_post(watch, body)
  if not watch.retain_until_ms then retain_until(watch, after_ms(RETENTION_MS)) end
  watch.notice_body = watch.notice_body or body
  persist(watch)
  for _, delivery in ipairs(terminal_deliveries) do
    if delivers(watch, delivery) and not watch[delivery.sent] then
      terminal_delivery(watch, watch.notice_body, delivery)
    end
  end
end

local function notice_pending(watch)
  for _, delivery in ipairs(terminal_deliveries) do
    if delivers(watch, delivery) and not watch[delivery.sent] then return true end
  end
  return false
end

muster.on("intent.ended", function(ev)
  if ev.outcome ~= "done" then return end
  local id, suffix = ev.operation:match("^(w_%d+)(:.*)$")
  local watch = watches[id]
  if not watch then return end
  for _, delivery in ipairs(terminal_deliveries) do
    if suffix == delivery.suffix then
      watch[delivery.sent] = true
      if not notice_pending(watch) then watch.notice_body = nil end
      persist(watch)
      return
    end
  end
end)

local function readable_output(text)
  local parts, start = {}, 1
  while start <= #text do
    local _, invalid = utf8.len(text, start)
    if not invalid then
      parts[#parts + 1] = text:sub(start)
      break
    end
    parts[#parts + 1] = text:sub(start, invalid - 1) .. string.format("\\x%02x", text:byte(invalid))
    start = invalid + 1
  end
  return (table.concat(parts):gsub("[%z\1-\8\11\12\14-\31\127]", function(byte)
    return string.format("\\x%02x", byte:byte())
  end))
end

local function finish(watch, state, reason, triggered)
  if not active(watch) then return end
  watch.state = state
  watch.reason = reason
  watch.triggered = watch.action and triggered or nil
  watch.ended_at_ms = muster.now_ms()
  cancel_timer(timeout_timers, watch.id)
  badge(watch.owner)
  persist(watch)
  if watch.triggered then run_action(watch, "matched", 1) end
  if watch.condition == "stream" and conditions.stream.finish(watch) then return end
  for _, part in ipairs(watch.conditions) do
    conditions[part.kind].stop(watch, part)
  end
  terminal_post(watch, "watch " .. watch.id .. " " .. reason)
end

local function expire(watch)
  if not watch.deadline_at_ms or muster.now_ms() < watch.deadline_at_ms then return false end
  finish(watch, "timed_out", "timed out after " .. duration_text(watch.timeout_ms))
  return true
end

local function part_of(watch, kind)
  for _, part in ipairs(watch.conditions) do
    if part.kind == kind then return part end
  end
end

local check_panes
local function maybe_finish(watch, panes_checked)
  if watch.starting or not active(watch) or expire(watch) then return end
  local panes = part_of(watch, "pane")
  if panes and not panes_checked then check_panes(watch, panes) end
  if not active(watch) then return end
  local notes = {}
  for _, part in ipairs(watch.conditions) do
    if not part.satisfied then return end
    if part.match_note then notes[#notes + 1] = part.match_note end
  end
  finish(watch, "done", "matched " .. watch.description .. table.concat(notes), true)
end

local function matched(watch, part, note)
  if not active(watch) or part.satisfied or expire(watch) then return end
  part.satisfied, part.match_note = true, note
  if watch.condition ~= "stream" then conditions[part.kind].stop(watch, part) end
  persist(watch)
  maybe_finish(watch)
end

local function arm_timeout(watch)
  if watch.deadline_at_ms then
    timeout_timers[watch.id] = muster.at(watch.deadline_at_ms, function() expire(watch) end)
  end
end

local function capacity(owner)
  local config = muster.config
  local function check(who, holding, limit)
    if #holding < limit then return end
    local ids = {}
    for _, watch in ipairs(holding) do ids[#ids + 1] = watch.id end
    local slots = #ids == 0 and "" or " (" .. table.concat(ids, ", ") .. ")"
    return who .. " reached the watch limit of " .. limit .. slots
  end
  local all, owned = {}, {}
  for _, watch in ipairs(selected()) do
    if active(watch) or not watch.retain_until_ms then
      all[#all + 1] = watch
      if owner and watch.owner == owner.pane then owned[#owned + 1] = watch end
    end
  end
  return check("this daemon", all, config.max_total)
    or (owner and check(pane_name(owner), owned, config.max_per_pane))
end

local function lifetime(ctx)
  local flags = ctx.flags
  local argv = ctx.args.argv
  local has_action = #argv > 0
  local caller = ctx.caller_pane or (ctx.pane and ctx.pane.pane)
  local owner = not flags.detached and caller and muster.pane(caller) or nil
  if flags.timeout and flags.forever then return nil, "choose one of --timeout and --forever" end
  if has_action and argv[1] == "" then return nil, "the trigger command requires an executable" end
  if not owner and (not (flags.wake or flags.notify or has_action) or not (flags.timeout or flags.forever)) then
    return nil, "detached watches require --timeout <duration> or --forever and a delivery target (--wake <pane>, --notify, or -- <argv...>)"
  end
  local wake = flags.wake and lookup_pane(flags.wake)
    or not flags.wake and not flags.notify and not has_action and owner
  if flags.wake and not wake then return nil, "no pane matches --wake " .. flags.wake end
  return { owner = owner, wake = wake, notify = flags.notify, timeout_ms = flags.timeout }
end

local function add(ctx)
  local life, err = lifetime(ctx)
  if not life then return refuse(err) end
  local parts, descriptions = {}, {}
  for _, kind in ipairs(condition_order) do
    local requested, invalid = conditions[kind].parse(ctx)
    if invalid then return refuse(invalid) end
    if requested then
      parts[#parts + 1] = { kind = kind, details = requested, satisfied = false }
      descriptions[#descriptions + 1] = requested.description
    end
  end
  if #parts == 0 then return refuse("choose a condition with --pane, --pid, --file, or --cmd") end
  local last = parts[#parts]
  if #parts > 1 and last.kind == "stream" and not last.details.once then
    return refuse("combining --cmd with another condition requires --once or --every")
  end
  local full = capacity(life.owner)
  if full then return refuse(full) end

  local number = (muster.store:get("last_id") or 0) + 1
  local saved, reason = muster.store:set("last_id", number)
  if not saved then return refuse("could not allocate a watch ID (" .. reason .. ")") end
  local watch = {
    id = "w_" .. number,
    number = number,
    state = "armed",
    starting = true,
    condition = #parts == 1 and last.kind or "and",
    conditions = parts,
    description = table.concat(descriptions, " and "),
    created_at_ms = muster.now_ms(),
    owner = life.owner and life.owner.pane or nil,
    owner_name = life.owner and pane_name(life.owner) or nil,
    wake = life.wake and life.wake.pane or nil,
    wake_daemon = life.wake and life.wake.source and life.wake.source.daemon or nil,
    wake_name = life.wake and pane_name(life.wake) or nil,
    notify = life.notify,
    action = #ctx.args.argv > 0 and { argv = ctx.args.argv, cwd = ctx.cwd ~= "" and ctx.cwd or nil } or nil,
    timeout_ms = life.timeout_ms,
    deadline_at_ms = life.timeout_ms and after_ms(life.timeout_ms) or nil,
  }
  local kept, save_error = persist(watch)
  if not kept then return refuse("could not keep watch " .. watch.id .. " (" .. save_error .. ")") end
  watches[watch.id] = watch
  arm_timeout(watch)
  badge(watch.owner)
  for _, part in ipairs(parts) do
    if watches[watch.id] ~= watch or not active(watch) or expire(watch) then break end
    local failed = conditions[part.kind].start(watch, part)
    if failed then
      clear(watch)
      return refuse(failed)
    end
  end
  if watches[watch.id] ~= watch then return refuse(watch.id .. " was cancelled before it started") end
  if watch.starting then
    watch.starting = nil
    persist(watch)
  end
  maybe_finish(watch)
  if not active(watch) then return watch.id .. " " .. watch.reason end

  local lifecycle = watch.owner and "stops when " .. watch.owner_name .. " closes for good"
    or "detached, runs until cancelled or its condition finishes"
  if watch.timeout_ms then lifecycle = lifecycle .. ", timeout " .. duration_text(watch.timeout_ms) end
  return watch.id .. " watching " .. watch.description .. " (" .. lifecycle .. ")"
end

local function owner_id(ref)
  if not ref then return nil end
  local pane = lookup_pane(ref)
  return pane and pane.pane or ref
end

local function describe(watch)
  local unreachable = {}
  local panes = part_of(watch, "pane")
  for _, ref in ipairs(panes and panes.details.panes or {}) do
    if watch.unreachable_since_ms and watch.unreachable_since_ms[ref.id] then
      unreachable[#unreachable + 1] = ref.name
    end
  end
  local link = #unreachable > 0 and "  unreachable: " .. table.concat(unreachable, ", ") or ""
  local action = watch.action and "  action configured" or ""
  return string.format("%s  %s  %s  %s%s%s", watch.id, watch.state,
    watch.description, watch.owner_name or "detached", link, action)
end

local function public_watch(watch)
  local result = {}
  for key, value in pairs(watch) do
    if key ~= "action" and key ~= "triggered" then result[key] = value end
  end
  if watch.action then result.action_configured = true end
  if #watch.conditions == 1 then result.details = watch.conditions[1].details end
  return result
end

local function list(ctx)
  local found = selected(owner_id(ctx.flags.pane), false)
  local lines, records = {}, {}
  for _, watch in ipairs(found) do
    lines[#lines + 1] = describe(watch)
    records[#records + 1] = public_watch(watch)
  end
  return { text = table.concat(lines, "\n"), json = muster.array(records) }
end

local function show(ctx)
  local watch = watches[ctx.args.id]
  if not watch then return refuse("no watch " .. ctx.args.id) end
  local lines = { describe(watch) }
  for _, part in ipairs(watch.conditions) do
    local state = part.satisfied and "satisfied" or "pending"
    lines[#lines + 1] = "  " .. state .. "  " .. part.details.description
  end
  if watch.reason then lines[#lines + 1] = watch.reason end
  return { text = table.concat(lines, "\n"), json = public_watch(watch) }
end

local function cancel(ctx)
  local id, owner, all = ctx.args.id, owner_id(ctx.flags.pane), ctx.flags.all
  if (id and 1 or 0) + (owner and 1 or 0) + (all and 1 or 0) ~= 1 then
    return refuse("choose one watch ID, --pane <ref>, or --all")
  end
  local found
  if id then
    local watch = watches[id]
    if not watch or not active(watch) then return refuse("no active watch " .. id) end
    found = { watch }
  else
    found = selected(owner, true)
  end
  for _, watch in ipairs(found) do clear(watch) end
  return "Cancelled " .. #found .. (#found == 1 and " watch" or " watches")
end

muster.on("pane.opened", function(ev)
  badges[ev.pane] = nil
  badge(ev.pane)
end)
muster.on("pane.forgotten", function(ev)
  badges[ev.pane] = nil
  for _, watch in ipairs(selected(ev.pane)) do
    if active(watch) or not watch.retain_until_ms then clear(watch) end
  end
end)

local states = {
  idle = true, done = true, blocked = true, working = true, crashed = true, stuck = true, error = true,
}

local function pane_condition(ctx)
  local flags = ctx.flags
  local until_states = flags["until"]
  if #flags.pane == 0 then
    if until_states or flags["fail-on-close"] then return nil, "--until and --fail-on-close require --pane" end
    return
  end
  if not until_states then return nil, "--pane requires --until <states>" end
  local wanted = {}
  for word in (until_states .. ","):gmatch("(.-),") do
    if not states[word] then return nil, "unknown watch state " .. word end
    wanted[word] = true
  end
  local panes, names, seen = {}, {}, {}
  for _, ref in ipairs(flags.pane) do
    local pane = lookup_pane(ref)
    if not pane then return nil, "no pane matches --pane " .. ref end
    if not seen[pane.pane] then
      seen[pane.pane] = true
      panes[#panes + 1] = {
        id = pane.pane, name = pane_name(pane), owned = pane.owned,
        daemon = pane.source and pane.source.daemon,
      }
      names[#names + 1] = pane_name(pane)
    end
  end
  return {
    panes = panes, wanted = wanted, fail_on_close = flags["fail-on-close"],
    description = table.concat(names, ", ") .. " until " .. until_states,
  }
end

check_panes = function(watch, part, ev)
  if not active(watch) or expire(watch) then return end
  local machines = {}
  for _, machine in ipairs(muster.machines()) do machines[machine.daemon] = machine.state end
  local now_ms = muster.now_ms()
  local fail_after_ms = muster.duration_ms(muster.config.unreachable_fail_after)
  local unreachable_since_ms = {}
  local last_unreachable = watch.unreachable_since_ms or {}
  local changed = false
  local due_ms, ready = nil, true
  for _, ref in ipairs(part.details.panes) do
    local closed = ev and ev.pane == ref.id and ev.kind == "pane.closed"
    local forgotten = ev and ev.pane == ref.id and ev.kind == "pane.forgotten"
    if forgotten or (closed and part.details.fail_on_close) then
      local why = forgotten and " closed permanently" or " closed"
      finish(watch, "failed", "failed: watched pane " .. ref.name .. why)
      return
    end
    local pane = muster.pane(ref.id)
    local link = not ref.owned and machines[ref.daemon] or nil
    if not ref.owned and (link == "unreachable" or link == "too_old"
      or (not link and not pane) or (pane and pane.state == "unreachable")) then
      ready = false
      local since_ms = last_unreachable[ref.id] or now_ms
      changed = changed or last_unreachable[ref.id] == nil
      unreachable_since_ms[ref.id] = since_ms
      if fail_after_ms > 0 then
        local fail_at_ms = since_ms + math.min(fail_after_ms, math.maxinteger - since_ms)
        if now_ms >= fail_at_ms then
          finish(watch, "failed", "failed: watched pane " .. ref.name .. " is unreachable")
          return
        end
        due_ms = math.min(due_ms or fail_at_ms, fail_at_ms)
      end
    else
      changed = changed or last_unreachable[ref.id] ~= nil
      if link and link ~= "current" then
        ready = false
      elseif not pane then
        if muster.pane.lifecycle(ref.id) == "unknown" then
          finish(watch, "failed", "failed: watched pane " .. ref.name .. " closed permanently")
          return
        end
        ready = false
      else
        local state = pane.state
        if not pane.harness and pane.display_state and pane.display_state ~= "unspecified" then
          state = pane.display_state
        end
        local wanted = part.details.wanted
        ready = ready and (wanted[state] or state == "done" and wanted.idle)
      end
    end
  end
  watch.unreachable_since_ms = next(unreachable_since_ms) and unreachable_since_ms or nil
  ready = not not ready
  if changed or part.satisfied ~= ready then
    part.satisfied = ready
    persist(watch)
  end
  cancel_timer(link_timers, watch.id)
  if due_ms then
    link_timers[watch.id] = muster.at(due_ms, function()
      check_panes(watch, part)
      maybe_finish(watch, true)
    end)
  end
end

conditions.pane = {
  parse = pane_condition,
  start = function(watch, part)
    for _, ref in ipairs(part.details.panes) do
      pane_watches[ref.id] = pane_watches[ref.id] or {}
      pane_watches[ref.id][watch.id] = watch
    end
    check_panes(watch, part)
  end,
  stop = function(watch, part)
    cancel_timer(link_timers, watch.id)
    for _, ref in ipairs(part.details.panes) do
      local held = pane_watches[ref.id]
      if held then
        held[watch.id] = nil
        if not next(held) then pane_watches[ref.id] = nil end
      end
    end
  end,
}

muster.on({ "pane.changed", "pane.opened", "pane.closed", "pane.forgotten" }, { scope = "all" }, function(ev)
  local held = pane_watches[ev.pane]
  if held then
    for _, watch in pairs(held) do
      check_panes(watch, part_of(watch, "pane"), ev)
      maybe_finish(watch, true)
    end
  end
end)

muster.on({ "machine.changed", "config.changed", "resync" }, { scope = "all" }, function()
  for _, watch in ipairs(selected(nil, true)) do
    if part_of(watch, "pane") then maybe_finish(watch) end
  end
end)

local function start_pid(watch, part, resumed)
  local details = part.details
  local handle, info = muster.proc.watch_pid(details.pid, {
    expected_start_time_ns = details.start_time_ns,
    on_exit = function(result)
      if watches[watch.id] ~= watch or not active(watch) or expire(watch) then return end
      local description = details.description
      if result.reason == "pid_reused" then
        finish(watch, "failed", "failed: " .. description .. " (pid_reused)")
      else
        local note = resumed and result.already_gone and " (gone_during_restart)" or nil
        matched(watch, part, note)
      end
    end,
  })
  if not handle then
    return "could not watch " .. details.description .. " (" .. (info.error or info.reason) .. ")"
  end
  pid_handles[watch.id] = handle
  if not resumed then
    details.start_time_ns = info.start_time_ns
    local saved, reason = persist(watch)
    if not saved then return "could not save PID identity for " .. watch.id .. " (" .. reason .. ")" end
  end
end

conditions.pid = {
  parse = function(ctx)
    local pid = ctx.flags.pid
    if not pid then return end
    if pid <= 0 or pid > 2147483647 then return nil, "--pid requires a positive process ID" end
    return { pid = pid, description = "PID " .. pid .. " exit" }
  end,
  start = start_pid,
  resume = function(watch, part)
    local failed = start_pid(watch, part, true)
    if failed then finish(watch, "failed", "failed: " .. failed) end
  end,
  stop = function(watch)
    local handle = pid_handles[watch.id]
    if handle then handle:stop() end
    pid_handles[watch.id] = nil
  end,
}

conditions.file = require("file"){
  expire = expire, finish = finish, matched = matched, persist = persist, after_ms = after_ms,
}

local function poll_condition(ctx)
  local flags = ctx.flags
  if not flags.every then return end
  if flags.every == 0 then return nil, "--every must be greater than zero" end
  if not flags.cmd or flags.cmd == "" then return nil, "--every requires --cmd <shell-command>" end
  if flags["on-line"] or flags.once or flags.throttle then return nil, "--every cannot be combined with stream options" end
  return {
    cmd = flags.cmd, cwd = ctx.cwd, match = flags.match, interval_ms = flags.every,
    description = flags.cmd .. " every " .. flags.every .. "ms",
  }
end

local function command_argv(details)
  return { "sh", "-c", details.cmd }
end

local function command_options(details)
  local cwd = details.cwd
  return { cwd = cwd ~= "" and cwd or nil, match = details.match }
end

local function poll_options(watch, part)
  local opts = command_options(part.details)
  opts.max_output_bytes = POLL_OUTPUT_BYTES
  if watch.deadline_at_ms then
    opts.timeout_ms = math.max(1, math.min(30000, watch.deadline_at_ms - muster.now_ms()))
  end
  return opts
end

local poll
local function arm_poll(watch, part, at_ms)
  watch.next_check_at_ms = at_ms
  persist(watch)
  poll_timers[watch.id] = muster.at(at_ms, function()
    poll_timers[watch.id] = nil
    poll(watch, part)
  end)
end

local function poll_result(watch, part, result, first)
  if watches[watch.id] ~= watch or not active(watch) or expire(watch) then return end
  local details = part.details
  if result.reason and (first or result.reason ~= "exec_limit") then
    local reason = "could not start " .. details.cmd .. " (" .. (result.error or result.reason) .. ")"
    if first then return reason end
    finish(watch, "failed", "failed: " .. reason)
    return
  end
  local satisfied = details.match ~= nil and result.matched or details.match == nil and result.ok
  if satisfied and not result.timed_out then
    local why = result.exit_code and " (exit " .. result.exit_code .. ")" or ""
    local output = result.stdout and readable_output(result.stdout) or ""
    if result.stdout_truncated then output = output .. "\n[stdout clipped]" end
    if output ~= "" then why = why .. "\n" .. output end
    matched(watch, part, why)
    return
  end
  arm_poll(watch, part, after_ms(details.interval_ms))
end

poll = function(watch, part)
  if expire(watch) then return end
  watch.next_check_at_ms = nil
  persist(watch)
  local opts = poll_options(watch, part)
  opts.on_exit = function(result) poll_result(watch, part, result, false) end
  local admitted = muster.exec(command_argv(part.details), opts)
  if not admitted.ok then poll_result(watch, part, admitted, false) end
end

conditions.every = {
  parse = poll_condition,
  start = function(watch, part)
    local result = muster.exec(command_argv(part.details), poll_options(watch, part))
    return poll_result(watch, part, result, true)
  end,
  resume = function(watch, part)
    arm_poll(watch, part, math.max(watch.next_check_at_ms or 0, muster.now_ms()))
  end,
  stop = function(watch)
    cancel_timer(poll_timers, watch.id)
  end,
}

muster.on("resync", function(ev)
  if ev.dropped ~= 0 then return end
  -- The old runtime resumes after a refused handoff with its execs already cancelled.
  for _, watch in ipairs(selected(nil, true)) do
    local polling = part_of(watch, "every")
    if watch.starting then
      clear(watch)
    elseif polling and not polling.satisfied and not poll_timers[watch.id] then
      conditions.every.resume(watch, polling)
    end
  end
end)

conditions.stream = require("stream"){
  command_options = command_options, command_argv = command_argv,
  readable_output = readable_output, post = post, notify = notify, terminal_post = terminal_post,
  finish = finish, matched = matched, persist = persist,
  run_action = function(watch, event, number) run_action(watch, event, number) end,
}

for _, id in ipairs(muster.store:keys()) do
  if id:match("^w_%d+$") then
    local watch = muster.store:get(id)
    if not watch.conditions then
      watch.conditions = { { kind = watch.condition, details = watch.details, satisfied = false } }
      watch.description, watch.details = watch.details.description, nil
    end
    watches[id] = watch
  end
end

run_action = require("action")(watches, notify)

local booted = false
local function boot(how)
  if booted then return end
  booted = true
  for _, watch in ipairs(selected()) do
    local stream = part_of(watch, "stream")
    if watch.starting and active(watch) then
      clear(watch)
    elseif active(watch) then
      if watch.owner and muster.pane.lifecycle(watch.owner) == "unknown" then
        clear(watch)
      else
        badge(watch.owner)
        if stream and not stream.satisfied then
          local why = how and "stopped because daemon restarted" or "stopped because the plugin reloaded"
          if watch.condition == "stream" then
            conditions.stream.recover(watch, stream)
            finish(watch, "done", why)
          else
            finish(watch, "failed", "failed: command " .. why)
          end
        elseif not expire(watch) then
          arm_timeout(watch)
          for _, part in ipairs(watch.conditions) do
            if not active(watch) then break end
            if not part.satisfied or part.kind == "pane" then
              local kind = conditions[part.kind]
              local resume = kind.resume or kind.start
              resume(watch, part)
            end
          end
          maybe_finish(watch)
        end
      end
    else
      local at_ms = watch.retain_until_ms
        or (watch.notice_sent or watch.notice_body) and watch.ended_at_ms + RETENTION_MS
      if at_ms then retain_until(watch, at_ms) end
      if watches[watch.id] and watch.triggered then run_action(watch, "matched", 1) end
      if watches[watch.id] and notice_pending(watch) then
        if watch.condition == "stream" and not watch.notice_body then
          conditions.stream.recover(watch, stream)
          conditions.stream.finish(watch)
        else
          terminal_post(watch, "watch " .. watch.id .. " " .. watch.reason)
        end
      end
    end
  end
end

local startup
muster.on("daemon.started", function(ev)
  startup = ev.how
  if startup ~= "restored" then boot(startup) end
end)
muster.after("0s", function() boot(startup) end)

local pane_arg = { type = "pane", help = "Filter by the pane that owns the watch." }
local add_flags = {
  detached = { type = "bool", help = "Keep the watch when the calling pane closes." },
  timeout = { type = "duration", help = "End the watch after this duration." },
  forever = { type = "bool", help = "Allow a detached watch to run indefinitely." },
  wake = { type = "pane", help = "Wake this pane when the watch has news." },
  notify = { type = "bool", help = "Raise a banner in Muster when the watch has news." },
  pane = { type = "pane", repeatable = true, help = "Watch this pane. Repeat to require each pane to match." },
  ["until"] = { type = "string", help = "Comma-separated states accepted for each watched pane." },
  ["fail-on-close"] = { type = "bool", help = "Fail as soon as a watched pane closes." },
  pid = { type = "int", help = "Watch this process ID until it exits." },
  file = { type = "string", repeatable = true, help = "Watch for a path to appear or change." },
  cmd = { type = "string", help = "Shell command to monitor." },
  every = { type = "duration", help = "Repeat a command check after this duration." },
  match = { type = "string", help = "Match a stdout line with a Rust regex." },
  ["on-line"] = { type = "bool", help = "Wake for lines from the command." },
  once = { type = "bool", help = "End the stream after its first matching batch." },
  throttle = { type = "duration", help = "Minimum time between wakes from this stream." },
}

muster.command("watch", {
  target = "caller",
  summary = "Watch for pane, process, file, or command conditions.",
  subcommands = {
    add = {
      summary = "Start a watch.", flags = add_flags, run = add,
      args = { { name = "argv", type = "string", variadic = true, help = "Run these arguments on a match." } },
    },
    list = { summary = "List watches on this daemon.", flags = { pane = pane_arg }, run = list },
    show = {
      summary = "Show a watch.",
      args = { { name = "id", type = "string", required = true } },
      run = show,
    },
    cancel = {
      summary = "Cancel active watches.",
      flags = { pane = pane_arg, all = { type = "bool", help = "Cancel all active watches." } },
      args = { { name = "id", type = "string" } },
      run = cancel,
    },
  },
})
