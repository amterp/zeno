local watches, pending, orphans = {}, {}, {}
local timer, due_ms
local retry_ms = 5000
local judge_all

local function schedule(at_ms)
  if not due_ms or at_ms < due_ms then due_ms = at_ms end
end

local function span(ms)
  local secs = math.max(0, ms) // 1000
  if secs >= 120 then return (secs // 60) .. " minutes" end
  return secs .. "s"
end

local function name(pane)
  return pane.name or pane.callsign or pane.id
end

local function shown(pane)
  local called = name(pane)
  return called == pane.id and called or called .. " (" .. pane.id .. ")"
end

local function note(pane, kind, since_ms, now_ms)
  local called, named = name(pane), shown(pane)
  local held = span(now_ms - since_ms)
  if kind == "waiting" then
    return string.format(
      "%s had been waiting on %s for %s at %s. "
        .. "`muster pane read --pane %s --turn` shows its last turn. Check whether it still needs help. "
        .. "Muster says this once for each declared wait.",
      named, pane.wait.reason, held, os.date("!%Y-%m-%dT%H:%M:%SZ", now_ms // 1000), called)
  elseif kind == "blocked" then
    return string.format(
      "%s is blocked at a dialog: it is at a dialog, waiting for somebody to answer it, and has been for %s. "
        .. "`muster pane read --pane %s` shows it and `muster pane send --pane %s --key <key>` answers it, "
        .. "or bring it forward with `muster pane show --pane %s` and ask the person. "
        .. "Muster says this once each time it blocks.",
      named, held, called, called, called)
  elseif kind == "stuck" then
    local reason = pane.unread
      and string.format("%s left %d bytes unread", pane.unread.program, pane.unread.bytes)
      or "nothing reaches it until somebody interrupts it"
    return string.format(
      "%s has stopped reading its input: %s. `muster pane restart --pane %s` ends it and "
        .. "resumes its session. Muster says this once each time it stops.", named, reason, called)
  end
  local waited = pane.facts.wait_ran_out
  local why = waited and string.format(
    "the wait it declared on %s ran out after %s with nothing ending it",
    waited, span(pane.facts.wait_limit_ms))
    or "its turn may have ended on an error, or it stopped without saying so"
  local no_reply = waited and "" or " If you told it to stand by or that nothing further is needed, "
    .. "post that with `muster msg post --no-reply` and Muster will not say this."
  return string.format(
    "%s went idle without posting since it went to work %s ago: %s. "
      .. "`muster pane read --pane %s --turn` shows what it printed.%s "
      .. "Muster says this once each time it goes idle.", named, held, why, called, no_reply)
end

local function stretch(pane, watch, now_ms)
  local activity, turn = pane.activity, pane.turn or { serial = 0 }
  if activity == "working" and turn.typed_by == "chore" then
    if watch.at_work and watch.turn == turn.serial then
      watch.at_work = false
      watch.worked_since_ms = watch.previous_work_ms
    end
  elseif activity == "working" or activity == "waiting" then
    if not watch.at_work and watch.worked_since_ms and turn.typed_by ~= "someone"
        and not pane.asked_since_post then return end
    if not watch.at_work then
      watch.previous_work_ms = watch.worked_since_ms
      watch.worked_since_ms = watch.dialog_since_ms or pane.work_since_ms or now_ms
      watch.turn = turn.serial
    end
    watch.at_work = true
    watch.dialog_since_ms = nil
  elseif activity == "blocked" and not watch.at_work then
    watch.dialog_since_ms = watch.dialog_since_ms or now_ms
  elseif activity == "idle" then
    watch.at_work = false
    watch.dialog_since_ms = nil
  end
end

local function need(pane, watch, helpers_at_work)
  if pane.unread or pane.activity == "stuck" then return "stuck" end
  if pane.activity == "blocked" then return "blocked", pane.block_since_ms end
  if pane.activity == "waiting" and pane.wait then return "waiting", pane.wait.since_ms end
  if pane.activity == "idle" and watch.worked_since_ms and not helpers_at_work
      and (not pane.last_post_ms or pane.last_post_ms < watch.worked_since_ms) then
    return "unreported", watch.worked_since_ms
  end
end

local function told_key(kind, episode)
  return "told_" .. kind, tostring(episode)
end

local function was_told(store, kind, episode)
  local key, value = told_key(kind, episode)
  return store:get(key) == value
end

local function remember_told(store, kind, episode)
  local key, value = told_key(kind, episode)
  store:set(key, value)
end

local function keep_watch(store, watch)
  local kept = store:get("watch") or {}
  local next_watch = {}
  local changed = false
  for _, key in ipairs{
    "maker", "at_work", "turn", "worked_since_ms", "previous_work_ms", "dialog_since_ms",
    "kind", "episode", "since_ms", "wait_since_ms", "wait_told", "migrated",
  } do
    next_watch[key] = watch[key]
    if kept[key] ~= watch[key] then changed = true end
  end
  if changed then store:set("watch", next_watch) end
end

local function hold_notice(pane, watch)
  if watch.held then return end
  watch.held = true
  muster.log.info("held", { helper = pane.id, maker = pane.maker, need = watch.kind })
end

local function request_maker(pane, watch, kind, episode, now_ms)
  local store = pane:store()
  -- One operation for each need of each episode, so a repeat of one already told tells nothing.
  local operation = table.concat({ "maker", pane.id, pane.maker, kind, episode }, ":")
  local draft = store:get("maker_draft")
  if not draft or draft.key ~= operation then
    draft = { key = operation, body = note(pane, kind, watch.since_ms, now_ms) }
    store:set("maker_draft", draft)
  end
  local telling = muster.post{
    to = pane.maker, between = { pane.id, pane.maker }, about = pane.id,
    retry_after = "0s",
    operation = operation, body = draft.body,
    expect = pane:expect("maker", "state", "turn", "rest", "block", "wait", "unread_input"),
    unless = { "out_of_reach" },
  }
  if telling.outcome and telling.submission then
    -- Answered from what the daemon remembers: the maker was told, or may have been.
    remember_told(store, kind, episode)
    store:delete("maker_draft")
  elseif telling.outcome then
    watch.retry_at_ms = now_ms + retry_ms
    schedule(watch.retry_at_ms)
  else
    pending[telling.submission] = { pane = pane.id, kind = kind, episode = episode }
    watch.maker_submission = telling.submission
  end
end

local function escalate(pane, watch, episode, limit_ms, now_ms)
  if not pane.block or not pane.block_since_ms or watch.person_submission
      or was_told(pane:store(), "person", episode) then return end
  local at_ms = pane.block_since_ms + limit_ms
  if now_ms < at_ms then return schedule(at_ms) end
  if not muster.person.in_reach then return end
  local maker = muster.pane(pane.maker)
  local body = string.format(
    "%s, a helper of %s, has been at a dialog for %s, and its maker has not answered it. "
      .. "Only somebody at its pane can answer it now, so Muster tells you, once. "
      .. "`muster pane show --pane %s` brings it forward.",
    shown(pane), maker and shown(maker) or pane.maker, span(now_ms - pane.block_since_ms), name(pane))
  local telling = muster.tell_person{
    retry_after = "0s",
    operation = "escalate:" .. pane.id .. ":" .. pane.block.number,
    about = pane.id, expect = pane:expect("block"), body = body,
  }
  if telling.outcome and telling.submission then
    remember_told(pane:store(), "person", episode)
  elseif telling.outcome then
    schedule(now_ms + retry_ms)
  else
    pending[telling.submission] = { pane = pane.id, kind = "person", episode = episode }
    watch.person_submission = telling.submission
  end
end

local function judge_helper(pane, helpers_at_work, now_ms)
  local watch = watches[pane.id]
  if not watch or watch.maker ~= pane.maker then
    watch = pane:store():get("watch") or {}
    if watch.maker ~= pane.maker then watch = { maker = pane.maker } end
    watches[pane.id] = watch
  end
  stretch(pane, watch, now_ms)
  local wait_since_ms = pane.wait and pane.wait.since_ms
  if wait_since_ms and watch.wait_since_ms ~= wait_since_ms then
    watch.wait_since_ms = wait_since_ms
    watch.wait_told = false
  end
  local kind, episode = need(pane, watch, helpers_at_work)
  if watch.kind ~= kind or (episode and watch.episode ~= episode) then
    watch.kind = kind
    watch.episode = episode or now_ms
    watch.since_ms = (kind ~= "unreported" and episode) or now_ms
    watch.held = nil
    watch.retry_at_ms = nil
  end
  local store = pane:store()
  if not watch.migrated then
    watch.migrated = true
    if kind and pane.facts.maker_told == kind then
      remember_told(store, kind, watch.episode)
    end
  end
  if kind == "waiting" and pane.facts.wait_noticed and not watch.wait_told then
    remember_told(store, kind, watch.episode)
    watch.wait_told = true
  end
  keep_watch(store, watch)
  if not kind then return end
  episode = watch.episode
  local cfg = pane:config()
  local settle_ms = muster.duration_ms(cfg.settle)
  if kind == "blocked" then
    escalate(pane, watch, episode, muster.duration_ms(cfg.escalate_after), now_ms)
  end
  if watch.maker_submission or was_told(store, kind, episode) then return end
  if kind == "unreported" and pane.facts.wait_ran_out and watch.wait_told then return end
  local limit_ms = kind == "waiting" and muster.duration_ms(cfg.wait_after) or settle_ms
  local at_ms = math.max(watch.since_ms + limit_ms, watch.retry_at_ms or 0)
  if now_ms < at_ms then return schedule(at_ms) end
  local maker = muster.pane(pane.maker)
  if maker and maker.owned and pane.maker_busy ~= "free" then
    return hold_notice(pane, watch)
  end
  request_maker(pane, watch, kind, episode, now_ms)
end

local function close_orphan(pane, now_ms)
  -- The settle is timed by the rest the watch reads and the close is guarded by the pane's own,
  -- so both must say the pane rests.
  if not pane.rest_since_ms or not pane.rest then return false end
  local at_ms = pane.rest_since_ms + muster.duration_ms(pane:config().settle)
  if now_ms < at_ms then
    schedule(at_ms)
    return false
  end
  local closing = pane:close{
    with_maker = true,
    retry_after = "0s",
    -- An orphan whose maker closed unseen has no number, and is closed once.
    operation = "close:" .. pane.id .. ":" .. (pane.orphan.number or 0),
    expect = pane:expect("orphan", "rest"),
  }
  if closing.submission and not closing.outcome then
    pending[closing.submission] = { pane = pane.id, kind = "close" }
  end
  schedule(now_ms + retry_ms)
  return true
end

local function orphan_notice(orphan, now_ms)
  local root = muster.config
  local at_ms = orphan.since_ms + muster.duration_ms(root.settle)
  if now_ms < at_ms then return schedule(at_ms) end
  if orphan.sent or orphan.submission then return end
  if #orphan.running == 0 then
    if orphan.closing then return end
    orphan.sent = true
    muster.log.info("orphans_closed", { maker = orphan.maker })
    return
  end
  if not muster.person.in_reach then
    if not orphan.held then
      orphan.held = true
      muster.log.info("orphans_held", { maker = orphan.maker })
    end
    return
  end
  table.sort(orphan.running)
  local key = "orphan:" .. orphan.maker .. ":" .. orphan.maker_closing
  -- Closings that came with no number are all closing 0, and are told apart by their time.
  if orphan.maker_closing == 0 then key = key .. ":" .. (orphan.since_ms or 0) end
  local draft = muster.store:get(key)
  if draft == true then orphan.sent = true return end
  if not draft then
    if #orphan.running == 1 then
      draft = string.format(
        "%s closed; its helper %s is still running, and closes once it is idle. "
          .. "`muster pane show --helpers-of %s` brings it forward, and it then stays open until you close it.",
        orphan.called, orphan.running[1], orphan.maker)
    else
      draft = string.format(
        "%s closed; %d of its helpers are still running, and each closes once it is idle: %s. "
          .. "`muster pane show --helpers-of %s` brings them forward, and they then stay open until you close them.",
        orphan.called, #orphan.running, table.concat(orphan.running, ", "), orphan.maker)
    end
    muster.store:set(key, draft)
  end
  -- The key names the maker and which closing of it, so it is the notice's operation too.
  local telling = muster.tell_person{
    retry_after = "0s",
    operation = key, about = orphan.maker, body = draft,
    expect = { orphan = { maker_closing = orphan.maker_closing } },
  }
  if telling.outcome and telling.submission then
    orphan.sent = true
    muster.store:set(key, true)
  elseif telling.outcome then
    schedule(now_ms + retry_ms)
  else
    orphan.submission = telling.submission
    pending[telling.submission] = { kind = "orphans", orphan = orphan, key = key }
  end
end

judge_all = function()
  if timer then timer:cancel() timer = nil end
  due_ms = nil
  local now_ms = muster.now_ms()
  local panes = muster.panes{ owned = true }
  local at_work, present = {}, {}
  for _, pane in ipairs(panes) do
    if pane.maker and (pane.activity == "working" or pane.activity == "waiting"
        or pane.activity == "blocked") then at_work[pane.maker] = true end
  end
  for _, orphan in pairs(orphans) do orphan.running, orphan.closing = {}, nil end
  for _, pane in ipairs(panes) do
    if pane.facts.lifecycle_revision and pane:config().enabled ~= false then
      if pane.orphan then
        local closing = close_orphan(pane, now_ms)
        local closed = pane.orphan
        if closed.called then
          -- A maker that closed on a machine that gave its closing no number: the notice names
          -- that closing 0, which no numbered closing is.
          local maker_closing = closed.maker_closing or 0
          local orphan = orphans[closed.maker]
          if not orphan or orphan.maker_closing ~= maker_closing then
            orphan = {
              maker = closed.maker, called = closed.called, maker_closing = maker_closing,
              since_ms = closed.since_ms, running = {},
            }
            orphans[closed.maker] = orphan
          end
          if closing then orphan.closing = true
          else table.insert(orphan.running, name(pane)) end
        end
      elseif pane.maker then
        present[pane.id] = true
        judge_helper(pane, at_work[pane.id], now_ms)
      end
    end
  end
  for id in pairs(watches) do
    if not present[id] then watches[id] = nil end
  end
  for maker, orphan in pairs(orphans) do
    orphan_notice(orphan, now_ms)
    if orphan.sent and not orphan.closing and #orphan.running == 0 then
      local key = "orphan:" .. maker .. ":" .. orphan.maker_closing
      if orphan.maker_closing == 0 then key = key .. ":" .. (orphan.since_ms or 0) end
      muster.store:delete(key)
      orphans[maker] = nil
    end
  end
  if due_ms then
    timer = muster.after(math.max(1, due_ms - now_ms) .. "ms", judge_all)
  end
end

muster._on_helpers_refresh(judge_all)
for _, event in ipairs{ "person.reach", "config.changed", "resync" } do
  muster.on(event, judge_all)
end
muster.on("daemon.started", function(ev)
  if ev.how == "restored" then
    for _, pane in ipairs(muster.panes{ owned = true }) do
      pane:store():delete("watch")
      pane:store():delete("maker_draft")
    end
  end
  judge_all()
end)

muster.on("intent.ended", function(ev)
  local request = pending[ev.submission]
  if not request then return end
  pending[ev.submission] = nil
  local done = ev.outcome == "done"
  local watch = watches[request.pane]
  if request.kind == "orphans" then
    request.orphan.submission = nil
    if done then
      request.orphan.sent = true
      muster.store:set(request.key, true)
      muster.log.info("orphans_told", { maker = request.orphan.maker })
    end
  elseif request.kind ~= "close" and watch then
    local pane = muster.pane(request.pane)
    if request.kind == "person" then
      watch.person_submission = nil
      if pane and done then
        remember_told(pane:store(), "person", request.episode)
        if not ev.already then muster.log.info("escalated", { helper = request.pane }) end
      end
    else
      watch.maker_submission = nil
      if pane and done then
        remember_told(pane:store(), request.kind, request.episode)
        pane:store():delete("maker_draft")
        if request.kind == "waiting" and watch.wait_since_ms == request.episode then
          watch.wait_told = true
          keep_watch(pane:store(), watch)
        end
        muster.log.info("told", { helper = request.pane, maker = watch.maker, need = request.kind })
      elseif not done and watch.kind == request.kind and watch.episode == request.episode then
        if pane and (ev.guard == "out_of_reach" or ev.reason == "unreachable") then
          hold_notice(pane, watch)
        end
        watch.retry_at_ms = muster.now_ms() + retry_ms
      end
    end
  end
  if done then
    judge_all()
  else
    local retry_at_ms = muster.now_ms() + retry_ms
    if not timer or retry_at_ms < due_ms then
      if timer then timer:cancel() end
      due_ms = retry_at_ms
      timer = muster.after(retry_ms .. "ms", judge_all)
    end
  end
end)
