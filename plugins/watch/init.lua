local watches = {}
local conditions = {}
local badges = {}
local pane_watches = {}
local poll_timers = {}
local POLL_OUTPUT_BYTES = 4096

local function refuse(reason)
  return { exit = 1, stderr = reason }
end

local function after_ms(delay_ms)
  local now_ms = muster.now_ms()
  return now_ms + math.min(delay_ms, math.maxinteger - now_ms)
end

local function pane_name(pane)
  return pane.callsign or pane.name or pane.pane
end

local function active(watch)
  return watch.state == "armed"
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
  conditions[watch.condition].stop(watch)
  badge(watch.owner)
end

local function post(watch, body, operation)
  return muster.post{
    to = watch.wake, about = watch.wake,
    body = body, operation = operation, delivery = "now", no_reply = true, await = false,
  }
end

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

local function finish(watch, state, reason)
  if not active(watch) then return end
  watch.state = state
  watch.reason = reason
  watch.ended_at_ms = muster.now_ms()
  local kind = conditions[watch.condition]
  badge(watch.owner)
  if not (kind.finish and kind.finish(watch)) then
    kind.stop(watch)
    post(watch, "watch " .. watch.id .. " " .. reason, watch.id .. ":ended")
  end
  muster.after("1h", function() clear(watch) end)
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
  local all = check("this daemon", selected(nil, true), config.max_total)
  return all or (owner and check(pane_name(owner), selected(owner.pane, true), config.max_per_pane))
end

local function lifetime(ctx)
  local flags = ctx.flags
  local caller = ctx.caller_pane or (ctx.pane and ctx.pane.pane)
  local owner = not flags.detached and caller and muster.pane(caller) or nil
  if flags.timeout and flags.forever then return nil, "choose one of --timeout and --forever" end
  if flags.timeout == 0 then return nil, "--timeout must be greater than zero" end
  if flags.forever and owner then return nil, "--forever requires --detached inside a pane" end
  if not owner and (not flags.wake or not (flags.timeout or flags.forever)) then
    return nil, "detached watches require --timeout <duration> or --forever and a delivery target (--wake <pane>, --notify, or -- <argv...>)"
  end
  local wake = flags.wake and muster.pane(flags.wake) or not flags.wake and owner
  if not wake then return nil, "no pane matches --wake " .. flags.wake end
  return { owner = owner, wake = wake, timeout_ms = flags.timeout }
end

local function add(ctx)
  local life, err = lifetime(ctx)
  if not life then return refuse(err) end
  local condition, details
  for _, kind in ipairs({ "pane", "every", "stream" }) do
    if conditions[kind] then
      local requested, invalid = conditions[kind].parse(ctx)
      if invalid then return refuse(invalid) end
      if requested then condition, details = kind, requested break end
    end
  end
  if not condition then return refuse("choose a condition with --pane or --cmd") end
  local full = capacity(life.owner)
  if full then return refuse(full) end

  local number = (muster.store:get("last_id") or 0) + 1
  local saved, reason = muster.store:set("last_id", number)
  if not saved then return refuse("could not allocate a watch ID (" .. reason .. ")") end
  local watch = {
    id = "w_" .. number,
    number = number,
    state = "armed",
    condition = condition,
    details = details,
    created_at_ms = muster.now_ms(),
    owner = life.owner and life.owner.pane or nil,
    owner_name = life.owner and pane_name(life.owner) or nil,
    wake = life.wake.pane,
    wake_name = pane_name(life.wake),
    timeout_ms = life.timeout_ms,
  }
  watches[watch.id] = watch
  badge(watch.owner)
  local failed = conditions[condition].start(watch)
  if failed then
    clear(watch)
    return refuse(failed)
  end
  if watches[watch.id] ~= watch then return refuse(watch.id .. " was cancelled before it started") end
  if not active(watch) then return watch.id .. " " .. watch.reason end

  local lifecycle = watch.owner and "stops when " .. watch.owner_name .. " closes for good"
    or "detached, runs until cancelled or its condition finishes"
  if watch.timeout_ms then lifecycle = lifecycle .. ", timeout " .. watch.timeout_ms .. "ms" end
  return watch.id .. " watching " .. details.description .. " (" .. lifecycle .. ")"
end

local function owner_id(ref)
  if not ref then return nil end
  local pane = muster.pane(ref)
  return pane and pane.pane or ref
end

local function describe(watch)
  return string.format("%s  %s  %s  %s", watch.id, watch.state, watch.details.description, watch.owner_name or "detached")
end

local function list(ctx)
  local found = selected(owner_id(ctx.flags.pane), false)
  local lines = {}
  for _, watch in ipairs(found) do lines[#lines + 1] = describe(watch) end
  return { text = table.concat(lines, "\n"), json = muster.array(found) }
end

local function show(ctx)
  local watch = watches[ctx.args.id]
  if not watch then return refuse("no watch " .. ctx.args.id) end
  return { text = describe(watch), json = watch }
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
  for _, watch in ipairs(selected(ev.pane, true)) do clear(watch) end
end)

local states = {
  idle = true, done = true, blocked = true, working = true, crashed = true, stuck = true, error = true,
}

local function pane_condition(ctx)
  local flags = ctx.flags
  local until_states = flags["until"]
  if #flags.pane == 0 then
    if until_states then return nil, "--until requires --pane" end
    return
  end
  if flags.cmd or flags.every or flags.match or flags["on-line"] or flags.once or flags.throttle then
    return nil, "--pane cannot be combined with a command check"
  end
  if not until_states then return nil, "--pane requires --until <states>" end
  local wanted = {}
  for word in (until_states .. ","):gmatch("(.-),") do
    if not states[word] then return nil, "unknown watch state " .. word end
    wanted[word] = true
  end
  local panes, names, seen = {}, {}, {}
  for _, ref in ipairs(flags.pane) do
    local pane = muster.pane(ref)
    if not pane then return nil, "no pane matches --pane " .. ref end
    if not seen[pane.pane] then
      seen[pane.pane] = true
      panes[#panes + 1] = { id = pane.pane, name = pane_name(pane), daemon = pane.source and pane.source.daemon }
      names[#names + 1] = pane_name(pane)
    end
  end
  return {
    panes = panes, wanted = wanted,
    description = table.concat(names, ", ") .. " until " .. until_states,
  }
end

local function check_panes(watch)
  for _, ref in ipairs(watch.details.panes) do
    local pane = muster.pane(ref.id)
    if not pane then return end
    local state = pane.state
    if not pane.harness and pane.display_state and pane.display_state ~= "unspecified" then
      state = pane.display_state
    end
    local wanted = watch.details.wanted
    if not wanted[state] and not (state == "done" and wanted.idle) then return end
  end
  finish(watch, "done", "matched " .. watch.details.description)
end

conditions.pane = {
  parse = pane_condition,
  start = function(watch)
    for _, ref in ipairs(watch.details.panes) do
      pane_watches[ref.id] = pane_watches[ref.id] or {}
      pane_watches[ref.id][watch.id] = watch
    end
    check_panes(watch)
  end,
  stop = function(watch)
    for _, ref in ipairs(watch.details.panes) do
      local held = pane_watches[ref.id]
      if held then
        held[watch.id] = nil
        if not next(held) then pane_watches[ref.id] = nil end
      end
    end
  end,
}

muster.on({ "pane.changed", "pane.opened" }, { scope = "all" }, function(ev)
  for _, watch in pairs(pane_watches[ev.pane] or {}) do check_panes(watch) end
end)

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

local function command_argv(watch)
  return { "sh", "-c", watch.details.cmd }
end

local function command_options(watch)
  local cwd = watch.details.cwd
  return { cwd = cwd ~= "" and cwd or nil, match = watch.details.match }
end

local poll
local function poll_result(watch, result, first)
  if watches[watch.id] ~= watch or not active(watch) then return end
  if result.reason and (first or result.reason ~= "exec_limit") then
    local reason = "could not start " .. watch.details.cmd .. " (" .. (result.error or result.reason) .. ")"
    if first then return reason end
    finish(watch, "failed", "failed: " .. reason)
    return
  end
  local matched = watch.details.match ~= nil and result.matched
    or watch.details.match == nil and result.ok
  if matched and not result.timed_out then
    local why = result.exit_code and " (exit " .. result.exit_code .. ")" or ""
    local output = result.stdout and readable_output(result.stdout) or ""
    if result.stdout_truncated then output = output .. "\n[stdout clipped]" end
    if output ~= "" then why = why .. "\n" .. output end
    finish(watch, "done", "matched " .. watch.details.description .. why)
    return
  end
  poll_timers[watch.id] = muster.at(after_ms(watch.details.interval_ms), function()
    poll_timers[watch.id] = nil
    poll(watch)
  end)
end

poll = function(watch)
  local opts = command_options(watch)
  opts.max_output_bytes = POLL_OUTPUT_BYTES
  opts.on_exit = function(result) poll_result(watch, result, false) end
  local admitted = muster.exec(command_argv(watch), opts)
  if not admitted.ok then poll_result(watch, admitted, false) end
end

conditions.every = {
  parse = poll_condition,
  start = function(watch)
    local opts = command_options(watch)
    opts.max_output_bytes = POLL_OUTPUT_BYTES
    local result = muster.exec(command_argv(watch), opts)
    return poll_result(watch, result, true)
  end,
  stop = function(watch)
    local timer = poll_timers[watch.id]
    if timer then timer:cancel() end
    poll_timers[watch.id] = nil
  end,
}

conditions.stream = require("stream"){
  command_options = command_options, command_argv = command_argv,
  readable_output = readable_output, post = post, finish = finish,
}

local pane_arg = { type = "pane", help = "Filter by the pane that owns the watch." }
local add_flags = {
  detached = { type = "bool", help = "Keep the watch when the calling pane closes." },
  timeout = { type = "duration", help = "End the watch after this duration." },
  forever = { type = "bool", help = "Allow a detached watch to run indefinitely." },
  wake = { type = "pane", help = "Wake this pane when the watch has news." },
  pane = { type = "pane", repeatable = true, help = "Watch this pane. Repeat to require each pane to match." },
  ["until"] = { type = "string", help = "Comma-separated states accepted for each watched pane." },
  cmd = { type = "string", help = "Shell command to monitor." },
  every = { type = "duration", help = "Repeat a command check after this duration." },
  match = { type = "string", help = "Match a stdout line with a Rust regex." },
  ["on-line"] = { type = "bool", help = "Wake for lines from the command." },
  once = { type = "bool", help = "End the stream after its first matching batch." },
  throttle = { type = "duration", help = "Minimum time between wakes from this stream." },
}

muster.command("watch", {
  target = "caller",
  summary = "Wake a pane when a command or pane condition matches.",
  subcommands = {
    add = { summary = "Start a watch.", flags = add_flags, run = add },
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
