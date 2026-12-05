local notice = require("notice")

local episodes, blocks, pending = {}, {}, {}
local started_ms = muster.now_ms()
local timer, due_ms
local retry_ms = 5000
local judge_all

local function schedule(at_ms)
  if not due_ms or at_ms < due_ms then due_ms = at_ms end
end

local function duration(value)
  return muster.duration_ms(value)
end

local function saved_key(held)
  local identity = held.group .. "/" .. held.member
  local direct = "holding/" .. identity
  if #direct <= 128 then return direct, identity end
  local hash = 0xcbf29ce484222325
  for index = 1, #identity do
    hash = (hash ~ identity:byte(index)) * 0x100000001b3
  end
  local stem = string.format("long-holding/%016x/", hash)
  local index = 1
  while true do
    local key = stem .. index
    local kept = episodes[key] and episodes[key].saved or muster.store:get(key)
    if not kept or kept.identity == identity then return key, identity end
    index = index + 1
  end
end

local function save(episode)
  muster.store:set(episode.key, episode.saved)
end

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
  for actor in string.gmatch(held.closed.by, "[^,]+") do
    if string.match(actor, "^%s*(.-)%s*$") == name then return true end
  end
  return false
end

local function who_waits(held)
  local facts = held.pane_facts
  local let_maker_hear = facts.activity == "blocked" or facts.activity == "stuck" or facts.unread_input
  local names = {}
  for _, author in ipairs(held.authors) do
    if author ~= held.member and author ~= "@muster" and not closed_by(held, author)
        and not (let_maker_hear and includes(facts.makers, author)) then
      names[#names + 1] = author
    end
  end
  return names
end

local function guard(held)
  local facts = held.pane_facts
  return {
    group = held.group, member = held.member, first = held.first,
    revision = facts.revision, epoch = facts.epoch, stale = held.stale,
  }
end

local function leave(episode, now_ms, reason)
  if episode.logged then
    muster.log.info("moving", {
      group = episode.group, member = episode.member, held_ms = now_ms - episode.since_ms,
    })
  end
  local to = {}
  for name in pairs(episode.waiting) do to[#to + 1] = name end
  if #to > 0 then
    table.sort(to)
    muster.log.info("untold_settled", {
      group = episode.group, member = episode.member, first = episode.saved.first,
      to = table.concat(to, ","), reason = reason,
    })
  end
  episode.logged, episode.waiting, episode.retry = nil, {}, {}
end

local function get_episode(held, key, identity, now_ms)
  local episode = episodes[key]
  if episode and episode.saved.first == held.first then return episode end
  if episode then leave(episode, now_ms, "read") end
  local saved = muster.store:get(key)
  if not saved or saved.first ~= held.first then
    saved = { first = held.first, sent = {}, drafts = {}, identity = identity }
  end
  if held.pane_facts.previously_told then saved.already_told = true end
  if held.pane_facts.previously_escalated then saved.escalated = true end
  episode = {
    key = key, group = held.group, member = held.member, saved = saved,
    since_ms = math.max(held.first_at_ms, started_ms), waiting = {},
    retry = {}, in_flight = {},
  }
  episodes[key] = episode
  return episode
end

local function wake(held, episode, now_ms)
  if episode.saved.wake_at_ms then return end
  local id = muster.wake_again {
    member = held.member, group = held.group, expect_first = held.first,
    op = episode.key,
  }
  if id then
    episode.saved.wake_at_ms = now_ms
    save(episode)
    pending[id] = { episode = episode, kind = "wake" }
  end
end

local function tell_poster(held, episode, recipient, now_ms, work_ms)
  if episode.saved.sent[recipient] or episode.saved.already_told then return end
  if episode.in_flight[recipient] then return end
  local next_ms = episode.retry[recipient] or 0
  if now_ms < next_ms then return schedule(next_ms) end
  local saved = episode.saved
  local draft = saved.drafts[recipient]
  if not draft then
    draft = notice.poster(held, now_ms, work_ms)
    saved.drafts[recipient] = draft
    save(episode)
  end
  local key = episode.key .. "/" .. held.first .. "/" .. recipient
  local id = muster.post {
    group = held.group, to = recipient, body = draft, expect_holding = guard(held),
    unless_busy = true, delivery_key = key, op = key,
  }
  episode.waiting[recipient] = true
  if id then
    episode.in_flight[recipient] = id
    pending[id] = { episode = episode, kind = "poster", recipient = recipient }
  else
    episode.retry[recipient] = now_ms + retry_ms
    schedule(episode.retry[recipient])
  end
end

local function escalate(held, episode, now_ms)
  if episode.saved.escalated or episode.escalating or not muster.person.in_reach then return end
  local facts = held.pane_facts
  if not held.pane or held.stale or (facts.activity ~= "blocked" and held.prompt ~= "covered") then return end
  if #facts.makers > 0 then return end
  for _, author in ipairs(held.authors) do
    if is_human(author) then return end
  end
  if episode.escalation_retry_ms and now_ms < episode.escalation_retry_ms then
    return schedule(episode.escalation_retry_ms)
  end
  local key = episode.key .. "/" .. held.first .. "/person"
  local body = episode.saved.person_draft
  if not body then
    body = notice.person(held, now_ms)
    episode.saved.person_draft = body
    save(episode)
  end
  local id = muster.tell_person {
    about = held.pane, body = body, expect_holding = guard(held), delivery_key = key,
    block = facts.activity == "blocked" and facts.state_since_ms or nil, op = key,
  }
  if id then
    episode.escalating = id
    pending[id] = { episode = episode, kind = "escalation", pane = held.pane }
  else
    episode.escalation_retry_ms = now_ms + retry_ms
    schedule(episode.escalation_retry_ms)
  end
end

local function judge_group(group, held, cfg, now_ms)
  local key, identity = saved_key(held)
  local facts = held.pane_facts
  local episode = episodes[key]
  if not episode and not held.stale and not facts.activity and not facts.agent_starting
      and (not held.closed or now_ms - held.closed.at_ms > duration(cfg.closed_within)) then
    return
  end
  local recipients = who_waits(held)
  if held.closed and #recipients == 0 then return end
  episode = get_episode(held, key, identity, now_ms)

  local phase = held.stale and "unreachable" or facts.agent_starting and "starting"
    or facts.activity == "working" and "working" or "rest"
  if episode.phase ~= phase then
    if episode.phase then leave(episode, now_ms, phase) end
    episode.phase = phase
    if phase ~= "rest" or episode.observed then episode.since_ms = now_ms end
    episode.observed = true
  end
  if phase == "starting" then return key end

  local working = phase == "working"
  local held_ms = now_ms - episode.since_ms
  local after_ms = duration(cfg.after)
  local due = episode.since_ms + (working and duration(cfg.worked_after) or after_ms)
  if now_ms < due then
    schedule(due)
    return key
  end
  local wake_again = phase == "rest" and (facts.activity == "idle" or facts.activity == "waiting")
    and held.can_ring and held.wake == "none" and not held.woken
  local wake_at_ms = episode.saved.wake_at_ms
  if not episode.logged then
    local unlock = wake_again and not wake_at_ms and "wake_again"
      or (#recipients == 0 and "nothing")
      or (episode.saved.already_told and "told_already") or "tell"
    notice.stalled(group, held, held_ms, unlock)
    episode.logged = true
  end
  if wake_again and not wake_at_ms then
    wake(held, episode, now_ms)
    schedule(now_ms + after_ms)
  elseif not working and wake_at_ms and now_ms < wake_at_ms + after_ms then
    schedule(wake_at_ms + after_ms)
  else
    for _, recipient in ipairs(recipients) do
      tell_poster(held, episode, recipient, now_ms, working and held_ms or nil)
    end
  end

  if phase == "rest" and not episode.saved.escalated then
    local due_person_ms = episode.since_ms + duration(cfg.escalate_after)
    if now_ms >= due_person_ms then
      escalate(held, episode, now_ms)
    else
      schedule(due_person_ms)
    end
  end
  return key
end

local function judge_block(pane, unread, now_ms)
  if not pane.block_since_ms or pane.maker or pane.quiet or pane.unread then return end
  local since_ms = pane.block_since_ms
  local cfg = pane:config()
  if cfg.enabled == false then return end
  local block = blocks[pane.id]
  if not block or block.since_ms ~= since_ms then
    block = { since_ms = since_ms }
    blocks[pane.id] = block
  end
  if unread or block.told or block.submission or not muster.person.in_reach then return end
  local due = math.max(since_ms + duration(cfg.long_block_after), block.retry_at_ms or 0)
  if now_ms < due then return schedule(due) end
  local key = "block/" .. pane.id .. "/" .. since_ms
  local kept = pane:store()
  local draft = kept:get("block_draft")
  if not draft or draft.since_ms ~= since_ms then
    draft = { since_ms = since_ms, body = notice.long_block(pane, now_ms) }
    kept:set("block_draft", draft)
  end
  local id = muster.tell_person {
    about = pane, block = since_ms, body = draft.body, delivery_key = key,
    unless_holding = true, op = "block",
  }
  if id then
    pending[id] = { kind = "block", pane = pane.id, block = block }
    block.submission = id
  else
    schedule(now_ms + retry_ms)
  end
end

judge_all = function()
  if timer then timer:cancel() end
  timer, due_ms = nil, nil
  local now_ms, cfg = muster.now_ms(), muster.config
  local groups, active, unread = {}, {}, {}
  for _, group in ipairs(muster.groups()) do
    if group.owned then groups[group.id] = group end
  end
  for _, held in ipairs(muster.holding()) do
    if held.pane then unread[held.pane] = true end
    local group = groups[held.group]
    if group and held.pane_facts then
      local key = judge_group(group, held, cfg, now_ms)
      if key then active[key] = true end
    end
  end
  for key, episode in pairs(episodes) do
    if not active[key] then
      leave(episode, now_ms, "read_or_left")
      episodes[key] = nil
      muster.store:delete(key)
    end
  end
  local open = {}
  for _, pane in ipairs(muster.panes{ owned = true, state = "blocked" }) do
    open[pane.id] = true
    judge_block(pane, unread[pane.id], now_ms)
  end
  for pane in pairs(blocks) do
    if not open[pane] then blocks[pane] = nil end
  end
  if due_ms then timer = muster.after(math.max(1, due_ms - now_ms) .. "ms", judge_all) end
end

muster.on("intent.done", function(ev)
  local request = pending[ev.id]
  if not request or ev.step ~= "line" then return end
  if ev.outcome == "lost" and muster.retry(ev) then return end
  pending[ev.id] = nil
  local now_ms = muster.now_ms()
  local done = ev.outcome == "done"
  local episode, kind = request.episode, request.kind
  if kind == "block" then
    local block = request.block
    block.submission = nil
    block.told = done or ev.reason == "already_told"
    if done then muster.log.info("long_block_told", { pane = request.pane }) end
    if not block.told then block.retry_at_ms = now_ms + retry_ms end
  elseif episodes[episode.key] == episode then
    if kind == "poster" then
      local recipient = request.recipient
      episode.in_flight[recipient] = nil
      if ev.outcome ~= "lost" then episode.saved.drafts[recipient] = nil end
      if done then
        episode.saved.sent[recipient] = true
        episode.waiting[recipient] = nil
        muster.log.info("told", { group = episode.group, member = episode.member, to = recipient })
      else
        if ev.reason == "recipient_busy" and not episode.retry[recipient] then
          muster.log.info("held", { group = episode.group, member = episode.member, to = recipient })
        end
        episode.retry[recipient] = now_ms + retry_ms
      end
      save(episode)
    elseif kind == "escalation" then
      episode.escalating = nil
      episode.saved.escalated = done or ev.reason == "already_told"
      if ev.outcome ~= "lost" then episode.saved.person_draft = nil end
      if done then muster.log.info("escalated", {
        group = episode.group, member = episode.member, pane = request.pane,
      }) end
      if not episode.saved.escalated then episode.escalation_retry_ms = now_ms + retry_ms end
      save(episode)
    end
  end
  judge_all()
end)

for _, event in ipairs{
  "daemon.started", "pane.state", "pane.closed", "person.reach", "config.changed",
  "resync", "link.changed",
} do
  muster.on(event, judge_all)
end
muster.on("msg.holding", { scope = "all" }, judge_all)
