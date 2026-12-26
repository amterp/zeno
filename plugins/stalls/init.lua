local notice = require("notice")

local episodes = {}
local started_ms = zeno.now_ms()

local function is_human(name)
  return name == "@human" or string.sub(name, 1, 7) == "@human@"
end

local function includes(list, name)
  for _, item in ipairs(list) do
    if item == name then return true end
  end
  return false
end

local function closed_by(held, name)
  if not held.closed then return false end
  for _, actor in ipairs(held.closed.by) do
    if string.match(actor, "^%s*(.-)%s*$") == name then return true end
  end
  return false
end

local function who_waits(held, state, pane)
  local let_parent_hear = state == "blocked" or state == "stuck" or state == "crashed"
    or state == "error" or (pane and pane.unread_input)
  local names = {}
  for _, author in ipairs(held.authors) do
    if author ~= held.member and author ~= "@zeno" and not closed_by(held, author)
        and not (let_parent_hear and includes(held.parents, author)) then
      names[#names + 1] = author
    end
  end
  return names
end

local function holding_key(held)
  return string.format("%d:%s:%d:%s", #held.group, held.group, #held.member, held.member)
end

local function poster_operation(episode, recipient)
  return "poster:" .. episode.operation .. ":" .. recipient
end

local function leave(episode, now_ms, reason)
  if not episode.logged then return end
  zeno.log.info("moving", {
    group = episode.group, member = episode.member, held_ms = now_ms - episode.since_ms,
  })
  local to = {}
  for _, name in ipairs(episode.recipients) do
    local known = zeno.intent(poster_operation(episode, name))
    if known and (not known.outcome or known.retry_at_ms) then
      to[#to + 1] = name
    end
  end
  if #to > 0 then
    table.sort(to)
    zeno.log.info("untold_settled", {
      group = episode.group, member = episode.member, first = episode.first,
      to = table.concat(to, ","), reason = reason,
    })
  end
  episode.logged = nil
end

local function observed(key, held, phase, work_since_ms, now_ms)
  local episode = episodes[key]
  if episode and episode.first ~= held.first then
    leave(episode, now_ms, "read")
    episode = nil
  end
  if not episode then
    episode = {
      group = held.group, member = held.member, first = held.first,
      operation = key .. ":" .. held.first, phase = phase,
      since_ms = phase == "rest" and math.max(held.first_at_ms, started_ms) or now_ms,
    }
    episodes[key] = episode
  elseif episode.phase ~= phase or (phase == "working" and episode.work_since_ms ~= work_since_ms) then
    leave(episode, now_ms, phase)
    episode.phase, episode.since_ms = phase, now_ms
  end
  if phase == "working" then episode.worked = true end
  episode.work_since_ms = work_since_ms
  return episode
end

local function ring(held, operation, now_ms, after_ms)
  return zeno.ring{
    retry_after = after_ms .. "ms", operation = operation,
    member = held.member, group = held.group, expect = { holding = held },
    data = { at_ms = now_ms },
  }
end

local function uncertain(known)
  if not known or known.reason == "guard" then return false end
  -- A retry that did nothing does not resolve an earlier unanswered try.
  return known.outcome == "unknown" or (known.data and known.data.uncertain) or false
end

local function draft(known, render, ...)
  if known and (not known.outcome or uncertain(known)) and known.data and known.data.body then
    return known.data.body
  end
  return render(...)
end

local function tell_poster(held, episode, recipient, now_ms, work_ms, interrupted)
  -- The guard asks for a window, and a program can show the person a notice with none open.
  local person = is_human(recipient)
  if person and not zeno.person.in_reach then return end
  local operation = poster_operation(episode, recipient)
  local known = zeno.intent(operation)
  if known and known.outcome == "done" then return end
  local same_phase = known and known.data and known.data.phase == episode.phase
    and known.data.since_ms == episode.since_ms
  if known and not same_phase and not uncertain(known) and known.step == "line"
      and (known.reason == "guard" or known.reason == "restarted") then
    -- This try submitted and did not post. A new phase has a fresh account to give.
    zeno.forget(operation)
    known = nil
  end
  local body = interrupted and draft(known, notice.interrupted, held, interrupted)
    or draft(known, notice.poster, held, now_ms, work_ms)
  zeno.post{
    retry_after = "5s", operation = operation,
    group = held.group, to = recipient, body = body,
    expect = { holding = held }, unless = not person and { "out_of_reach" } or nil,
    data = {
      log = "told", fields = { group = held.group, member = held.member, to = recipient },
      phase = episode.phase, since_ms = episode.since_ms, body = body,
      uncertain = uncertain(known),
      held_logged = same_phase and (known.guard == "out_of_reach" or known.data.held_logged) or false,
    },
  }
end

local function escalate(held, episode, state, pane, now_ms, after)
  if not held.pane or held.stale or (state ~= "blocked" and held.prompt ~= "covered") then return end
  if #held.parents > 0 then return end
  for _, author in ipairs(held.authors) do
    if is_human(author) then return end
  end
  local at_ms = episode.since_ms + zeno.duration_ms(after)
  if now_ms < at_ms then return zeno.again{ at_ms = at_ms } end
  if not zeno.person.in_reach then return end
  local operation = "person:" .. episode.operation
  local known = zeno.intent(operation)
  if known and known.outcome == "done" then return end
  local block = state == "blocked" and pane and pane.block and pane.block.number or nil
  if known and uncertain(known) and known.data then block = known.data.block end
  local body = draft(known, notice.person, held, now_ms)
  zeno.post{ to = "@human", track_reply = true,
    retry_after = "5s", about = held.pane, body = body,
    expect = { holding = held, block = block }, operation = operation,
    data = {
      log = "escalated", fields = { group = held.group, member = held.member, pane = held.pane },
      body = body, block = block, uncertain = uncertain(known),
    },
  }
end

-- A member with no agent is no stall unless its pane closed recently. An episode that never got
-- past starting has not begun: after a restart every pane not yet restored reads as starting,
-- including ones closed days before.
local function settled_without_agent(key, held, state, cfg, now_ms)
  if held.stale or state or held.agent_starting then return false end
  local closed_long_ago = held.closed
    and now_ms - held.closed.at_ms > zeno.duration_ms(cfg.closed_within)
  if closed_long_ago then return true end
  local episode = episodes[key]
  return not held.closed and (not episode or episode.phase == "starting")
end

local function watch_holding(group, held, cfg, now_ms)
  local key = holding_key(held)
  local state, pane = notice.member_state(held)
  if settled_without_agent(key, held, state, cfg, now_ms) then return end
  local recipients = who_waits(held, state, pane)
  if held.closed and #recipients == 0 then return end
  local queued = held.wake == "pending" or held.wake == "held"
  local blocked_since_ms = state == "blocked" and (held.state_since_ms or pane.state_since_ms)
  local turn = pane and pane.turn
  -- Detection can open a pane's first turn when it first sees the startup dialog.
  local dialog_opened_turn = blocked_since_ms and turn and turn.number == 1 and turn.by == "unknown"
    and turn.since_ms >= blocked_since_ms
  local previous = episodes[key]
  local started = (turn and not dialog_opened_turn)
    or (previous and previous.first == held.first and previous.worked)
  local blocked = blocked_since_ms and held.first_at_ms < blocked_since_ms
  local exited = state == "crashed" or state == "error"
  local interrupted = not held.stale and not started and queued and (blocked or exited) and state or nil
  local phase = held.stale and "unreachable" or interrupted and "interrupted"
    or held.agent_starting and "starting"
    or state == "working" and "working" or "rest"
  local episode = observed(key, held, phase, pane and pane.state_since_ms, now_ms)
  episode.recipients = recipients
  if phase == "starting" then return key end

  local working = phase == "working"
  local held_ms = now_ms - episode.since_ms
  local after_ms = zeno.duration_ms(cfg.after)
  local at_ms = episode.since_ms + (working and zeno.duration_ms(cfg.worked_after) or after_ms)
  if not interrupted and now_ms < at_ms then
    zeno.again{ at_ms = at_ms }
    return key
  end

  local operation = "ring:" .. episode.operation
  local known = zeno.intent(operation)
  local asked = known and known.submission
  local wake_again = phase == "rest" and (state == "idle" or state == "waiting")
    and held.can_ring and held.wake == "none" and not held.woken
  if not episode.logged then
    local unlock = wake_again and not asked and "wake_again" or (#recipients == 0 and "nothing") or "tell"
    notice.stalled(group, held, held_ms, unlock)
    episode.logged = true
  end
  local rang_at_ms = asked and known.data and known.data.at_ms
  local ring_wait_ms = math.max(1, after_ms)
  if wake_again and not asked then
    local ringing = ring(held, operation, now_ms, ring_wait_ms)
    if ringing.submission then zeno.again{ at_ms = now_ms + ring_wait_ms } end
  elseif not working and rang_at_ms and now_ms < rang_at_ms + ring_wait_ms then
    zeno.again{ at_ms = rang_at_ms + ring_wait_ms }
  else
    for _, recipient in ipairs(recipients) do
      tell_poster(held, episode, recipient, now_ms, working and held_ms or nil, interrupted)
    end
  end

  if phase == "rest" or phase == "interrupted" then
    escalate(held, episode, state, pane, now_ms, cfg.escalate_after)
  end
  return key
end

zeno.watch({
  "msg.holding", "pane.state", "pane.turn", "pane.harness", "pane.unread_input", "pane.closed",
  "machine.changed", "person.reach",
}, function()
  local now_ms, cfg = zeno.now_ms(), zeno.config
  local groups, active = {}, {}
  for _, held in ipairs(zeno.holding()) do
    -- One by one: a daemon can know hundreds of groups, and this runs at every pane's change.
    local group = groups[held.group] or zeno.group(held.group)
    groups[held.group] = group
    if group and group.owned and held.revision then
      local key = watch_holding(group, held, cfg, now_ms)
      if key then active[key] = true end
    end
  end
  for key, episode in pairs(episodes) do
    if not active[key] then
      leave(episode, now_ms, "read_or_left")
      episodes[key] = nil
    end
  end
end)

local function watch_block(pane)
  if not pane.block or pane.parent or pane.quiet or pane.unread_input then return end
  if not zeno.person.in_reach or #zeno.holding{ pane = pane.pane } > 0 then return end
  local now_ms = zeno.now_ms()
  local at_ms = pane.block.since_ms + zeno.duration_ms(pane:config().long_block_after)
  if now_ms < at_ms then return zeno.again{ at_ms = at_ms } end
  local operation = "blocked:" .. pane.pane .. ":" .. pane.block.number
  local known = pane:intent(operation)
  if known and known.outcome == "done" then return end
  local body = draft(known, notice.long_block, pane, now_ms)
  zeno.post{ to = "@human", track_reply = true,
    about = pane, body = body, operation = operation, retry_after = "5s",
    expect = pane:expect("block"), unless = { "holding" },
    data = { log = "long_block_told", fields = { pane = pane.pane }, body = body,
             uncertain = uncertain(known) },
  }
end

local blocks = { owned = true, state = "blocked" }
local long_block = zeno.watch_panes({
  "msg.holding", "pane.state", "pane.unread_input", "pane.parent", "pane.changed", "person.reach",
}, blocks, watch_block)

-- A removed member is no longer among the panes the group event runs the watch for.
zeno.on("msg.holding", { scope = "all" }, function(ev)
  if ev.holding then return end
  for _, pane in ipairs(zeno.panes(blocks)) do long_block:run(pane) end
end)

-- A pane somebody made is its parent's to hear about, which the helpers plugin sees to. A wait
-- the screen shows, or one with a limit, ends by itself well inside any threshold worth setting.
local function watch_wait(pane)
  local wait = pane.wait
  if pane.state ~= "waiting" or not wait or wait.source ~= "declared" or wait.ran_out then return end
  if pane.parent or pane.quiet then return end
  local cfg = pane:config()
  if not cfg.notify_long_wait or not zeno.person.in_reach then return end
  local now_ms = zeno.now_ms()
  -- Zeno is ending the wait at its deadline, and tells the agent itself.
  if wait.deadline_ms and wait.deadline_ms <= now_ms then return end
  local at_ms = wait.since_ms + zeno.duration_ms(cfg.long_wait_after)
  if now_ms < at_ms then return zeno.again{ at_ms = at_ms } end
  local operation = "waited:" .. pane.pane .. ":" .. wait.number
  local known = pane:intent(operation)
  if known and known.outcome == "done" then return end
  local body = draft(known, notice.long_wait, pane, now_ms)
  zeno.post{ to = "@human", track_reply = true,
    about = pane, body = body, operation = operation, retry_after = "5s",
    expect = pane:expect("wait"),
    data = { log = "long_wait_told", fields = { pane = pane.pane }, body = body,
             uncertain = uncertain(known) },
  }
end

zeno.watch_panes({
  "pane.state", "pane.parent", "pane.changed", "person.reach",
}, { owned = true, state = "waiting" }, watch_wait)

local RESTART = "Restart it"

-- A crashed helper is its parent's to hear about, as a helper's long wait is. The settle lets a
-- machine that is shutting down, which ends every agent with a signal, go without a notice each.
local function watch_crash(pane)
  local crash = pane.crash
  if not crash or pane.parent or pane.quiet then return end
  local cfg = pane:config()
  if not cfg.notify_crash or not zeno.person.in_reach then return end
  local now_ms = zeno.now_ms()
  local at_ms = crash.since_ms + zeno.duration_ms(cfg.crash_settle)
  if now_ms < at_ms then return zeno.again{ at_ms = at_ms } end
  -- The notice names the crash report, which macOS writes some seconds after the crash.
  if crash.report_pending then return zeno.again{ after = "3s" } end
  local operation = "crashed:" .. pane.pane .. ":" .. crash.number
  local known = pane:intent(operation)
  if known and known.outcome == "done" then return end
  local body = draft(known, notice.crashed, pane, now_ms)
  zeno.post{ to = "@human", track_reply = true,
    about = pane, body = body, operation = operation, retry_after = "5s",
    options = crash.resumes and { RESTART } or nil,
    expect = pane:expect("state"),
    data = { log = "crash_told", fields = { pane = pane.pane }, body = body,
             uncertain = uncertain(known), crash = crash.number },
  }
end

-- Only while the pane is still in the crash its banner told of: an agent somebody restarted
-- since, or that crashed again, is not the one the person asked about.
zeno.on("msg.answered", function(ev)
  local data = ev.data
  if ev.answer ~= RESTART or not data or data.log ~= "crash_told" then return end
  local pane = zeno.pane(ev.pane)
  if not pane or not pane.crash or pane.crash.number ~= data.crash then return end
  zeno.pane.restart(pane.pane, {
    operation = "restart:" .. pane.pane .. ":" .. data.crash,
    expect = pane:expect("state"),
  })
end)

zeno.watch_panes({
  "pane.state", "pane.parent", "pane.changed", "person.reach",
}, { owned = true, state = "crashed" }, watch_crash)

zeno.on("intent.ended", function(ev)
  local data = ev.data
  if not data or not data.log then return end
  if ev.outcome == "done" and not ev.already then
    zeno.log.info(data.log, data.fields)
  elseif data.log == "told" and ev.guard == "out_of_reach" and not data.held_logged then
    zeno.log.info("held", data.fields)
  end
end)
