local watches = {}
local conditions = {}
local badges = {}

local function refuse(reason)
  return { exit = 1, stderr = reason }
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
  badge(watch.owner)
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
  for _, parse in ipairs(conditions) do
    condition, details = parse(ctx)
    if condition or details then break end
  end
  if not condition then return refuse(details or "choose a condition with --pane or --cmd") end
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

  local lifecycle = watch.owner and "stops when " .. watch.owner_name .. " closes for good"
    or "detached, runs until cancelled or its condition finishes"
  if watch.timeout_ms then lifecycle = lifecycle .. ", timeout " .. watch.timeout_ms .. "ms" end
  return watch.id .. " watching " .. condition .. " (" .. lifecycle .. ")"
end

local function owner_id(ref)
  if not ref then return nil end
  local pane = muster.pane(ref)
  return pane and pane.pane or ref
end

local function describe(watch)
  return string.format("%s  %s  %s  %s", watch.id, watch.state, watch.condition, watch.owner_name or "detached")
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

local pane_arg = { type = "pane", help = "Filter by the pane that owns the watch." }
local add_flags = {
  detached = { type = "bool", help = "Keep the watch when the calling pane closes." },
  timeout = { type = "duration", help = "End the watch after this duration." },
  forever = { type = "bool", help = "Allow a detached watch to run indefinitely." },
  wake = { type = "pane", help = "Wake this pane when the watch has news." },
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
