local function span(ms)
  local secs = math.max(0, ms) // 1000
  if secs >= 120 then return (secs // 60) .. " minutes" end
  return secs .. "s"
end

local function name(pane)
  return pane.name or pane.callsign or pane.pane
end

-- What a command names the pane by: a name can hold spaces.
local function address(pane)
  return pane.callsign or pane.pane
end

local function shown(pane, called)
  called = called or name(pane)
  return called == pane.pane and called or called .. " (" .. pane.pane .. ")"
end

local function note(pane, need, now_ms, called)
  local kind, since_ms = need.kind, need.since_ms
  local named, at = shown(pane, called), address(pane)
  local held = span(now_ms - since_ms)
  if kind == "waiting" then
    local deadline = ""
    if pane.wait.deadline_ms then
      deadline = " It is " .. span(now_ms - pane.wait.deadline_ms)
        .. " past the deadline it gave, and the wait still stands."
    end
    return string.format(
      "%s had been waiting on %s for %s at %s.%s "
        .. "`zeno pane read --pane %s --turn` shows its last turn. Check whether it still needs help. "
        .. "Zeno says this once for each declared wait.",
      named, pane.wait.reason, held, os.date("!%Y-%m-%dT%H:%M:%SZ", now_ms // 1000), deadline, at)
  elseif kind == "blocked" then
    return string.format(
      "%s is blocked at a dialog: it is at a dialog, waiting for somebody to answer it, and has been for %s. "
        .. "`zeno pane read --pane %s` shows it and `zeno pane send --pane %s --key <key>` answers it, "
        .. "or bring it forward with `zeno pane show --pane %s` and ask the person. "
        .. "Zeno says this once each time it blocks.",
      named, held, at, at, at)
  elseif kind == "asks" then
    return string.format(
      "%s has a question open for the person: %s asks: %s. It has been open for %s. "
        .. "Only the person can answer it, in the window that shows the pane. "
        .. "`zeno pane show --pane %s` brings it forward. Zeno says this once for each question.",
      named, pane.asks.type, pane.asks.title, held, at)
  elseif kind == "crashed" then
    local crash = pane.crash
    local how = crash.signal ~= ""
      and string.format("%s ended it (exit status %d)", crash.signal, crash.exit_status)
      or string.format("it exited with status %d", crash.exit_status)
    local report = ""
    if crash.report_path ~= "" then
      local label = crash.report_path:sub(-4) == ".ips"
        and " macOS wrote a crash report: " or " Linux saved a core dump: "
      report = label .. crash.report_path .. "."
    end
    local next = crash.resumes
      and string.format(
        "`zeno pane restart --pane %s` resumes its session; nothing restarts it unasked.", at)
      or "It had reported no session, so nothing can resume it: start an agent in its pane, "
        .. "or close it."
    return string.format(
      "%s crashed %s ago: its agent (%s) is gone, and %s.%s "
        .. "`zeno pane read --pane %s` shows what it left on its screen. %s "
        .. "Zeno says this once for each crash.",
      named, held, crash.harness, how, report, at, next)
  elseif kind == "stuck" then
    local reason = pane.unread_input
      and string.format("%s left %d bytes unread", pane.unread_input.program, pane.unread_input.bytes)
      or "nothing reaches it until somebody interrupts it"
    return string.format(
      "%s has stopped reading its input: %s. `zeno pane restart --pane %s` ends it and "
        .. "resumes its session. Zeno says this once each time it stops.", named, reason, at)
  end
  local waited = pane.wait and pane.wait.ran_out and pane.wait
  local why
  if need.subagents then
    why = string.format(
      "its harness still reports %d sub-agent%s running, %s after it went idle, "
        .. "which can be a sub-agent whose end was never reported",
      need.subagents, need.subagents == 1 and "" or "s", span(now_ms - pane.rest.since_ms))
  elseif waited then
    local whose = waited.source == "screen" and "its screen showed" or "it declared"
    why = string.format("the wait %s on %s ran out after %s with nothing ending it",
      whose, waited.reason, span(waited.limit_ms))
  else
    why = "its turn may have ended on an error, or it stopped without saying so"
  end
  local no_reply = waited and "" or " If you told it to stand by or that nothing further is needed, "
    .. "post that with `zeno msg post --no-reply` and Zeno will not say this."
  return string.format(
    "%s went idle without posting since it went to work %s ago: %s. "
      .. "`zeno pane read --pane %s --turn` shows what it printed.%s "
      .. "Zeno says this once each time it goes idle.", named, held, why, at, no_reply)
end

local function parent_body(pane, need, now_ms)
  local called = name(pane)
  local budget_bytes = 3072
  local fallback = address(pane)
  if #called > budget_bytes then return note(pane, need, now_ms, fallback) end
  local body = note(pane, need, now_ms, called)
  -- Leave room for operation metadata and JSON escaping in the 4 KiB data limit.
  local _, escaped = body:gsub('[%c"\\]', "")
  if #body + 5 * escaped > budget_bytes then
    return note(pane, need, now_ms, fallback)
  end
  return body
end

local function orphans_body(orphan, running)
  local called = orphan.parent_label or orphan.parent
  if #running == 1 then
    return string.format(
      "%s closed; its helper %s is still running, and closes once it is idle. "
        .. "`zeno pane show --helpers-of %s` brings it forward, and it then stays open until you close it.",
      called, running[1], orphan.parent)
  else
    return string.format(
      "%s closed; %d of its helpers are still running, and each closes once it is idle: %s. "
        .. "`zeno pane show --helpers-of %s` brings them forward, and they then stay open until you close them.",
      called, #running, table.concat(running, ", "), orphan.parent)
  end
end

-- Each parent is told of a need once: a helper handed to another parent tells it again.
local function to_parent(pane, kind, episode)
  return "parent:" .. pane.pane .. ":" .. pane.parent .. ":" .. kind .. ":" .. episode
end

local function told(pane, kind, episode)
  local intent = pane:intent(to_parent(pane, kind, episode))
  return intent ~= nil and intent.outcome == "done"
end

local function subagents(pane)
  return pane.facts and pane.facts.subagents or 0
end

-- By helper pane: the work episode whose idle notice its sub-agents held, and when the last of
-- them ended. Lost on a reload, which at worst lets one notice go out without its settle.
local held = {}

-- When an idle helper with no helpers of its own may be reported: after its sub-agents, for at
-- most `wait_after` from when it went idle, since a sub-agent whose end is never reported would
-- otherwise silence it for good. Returns nil while they hold it, and the sub-agents still
-- reported when the limit is what ended the hold.
local function after_subagents(pane, now_ms)
  local work, rest_ms = pane.work.number, pane.rest.since_ms
  local hold = held[pane.pane]
  if hold and hold.work ~= work then hold = nil end
  local running = subagents(pane)
  if running > 0 then
    local limit_ms = rest_ms + zeno.duration_ms(pane:config().wait_after)
    if now_ms >= limit_ms then return rest_ms, running end
    held[pane.pane] = { work = work }
    zeno.again{ at_ms = limit_ms }
    return nil
  end
  if not hold then
    held[pane.pane] = nil
    return rest_ms
  end
  -- The settle starts when the last sub-agent ends: a helper they woke starts its next turn a
  -- moment after its harness reports them stopped.
  hold.released_ms = hold.released_ms or now_ms
  held[pane.pane] = hold
  return math.max(rest_ms, hold.released_ms)
end

-- What the helper needs somebody for: a kind, the episode it is, the fields that guard it,
-- when it began, and when the wait before saying so starts.
local function need(pane, now_ms)
  local unread, block, wait, crash = pane.unread_input, pane.block, pane.wait, pane.crash
  if crash then
    if not pane:config().notify_crash then return end
    -- The notice names the crash report, which macOS writes some seconds after the crash.
    if crash.report_pending then return zeno.again{ after = "3s" } end
    return { kind = "crashed", episode = crash.number, guard = { "state" },
             since_ms = crash.since_ms, from_ms = crash.since_ms }
  elseif unread then
    return { kind = "stuck", episode = unread.number, guard = { "unread_input" },
             since_ms = unread.since_ms, from_ms = unread.since_ms }
  elseif block then
    return { kind = "blocked", episode = block.number, guard = { "block", "wait" },
             since_ms = block.since_ms, from_ms = block.since_ms }
  elseif pane.state == "waiting" and wait then
    -- As today: a declared wait, unless nothing but its own limit ends it.
    if wait.source == "declared" and (wait.ends_on or not wait.limit_ms) then
      -- A wake does not end the wait, but the turn it began was work, not waiting: count from
      -- when the helper stopped.
      local since_ms = wait.since_ms
      local turn = pane.turn
      if turn and turn.since_ms and turn.since_ms > since_ms and pane.state_since_ms then
        since_ms = math.max(since_ms, pane.state_since_ms)
      end
      -- A deadline is when the helper said to worry. Zeno ends the wait there and wakes the
      -- helper itself, so its parent hears only of a wait still standing a settle later.
      if wait.deadline_ms then
        return { kind = "waiting", episode = wait.number, guard = { "wait" },
                 since_ms = since_ms, from_ms = math.max(since_ms, wait.deadline_ms),
                 after = "settle" }
      end
      return { kind = "waiting", episode = wait.number, guard = { "wait" },
               since_ms = since_ms, from_ms = since_ms, after = "wait_after" }
    end
  elseif pane.rest and pane.work and not pane.work.reported then
    -- A parent told that the wait ran long is not told again when it runs out.
    if wait and wait.ran_out and told(pane, "waiting", wait.number) then return end
    -- A helper whose own helpers are still at it has not finished. Look again when one of
    -- them changes, and when it gains or loses one.
    zeno.again{ panes = { parent = pane.pane } }
    -- Before the helpers, so a sub-agent that ends while one of them works still starts the settle.
    local from_ms, running = after_subagents(pane, zeno.now_ms())
    if not from_ms then return end
    for _, helper in ipairs(zeno.panes{ parent = pane.pane }) do
      if not helper.rest then return end
    end
    return { kind = "unreported", episode = pane.work.number, guard = { "work", "rest" },
             since_ms = pane.work.since_ms, from_ms = from_ms, subagents = running }
  end
end

-- What the code of the helper's type asks the person. Its agent's own needs stand beside it.
local function question(pane)
  local asks = pane.asks
  if not asks then return end
  return { kind = "asks", episode = asks.since_ms, guard = {},
           since_ms = asks.since_ms, from_ms = asks.since_ms }
end

local function tell(pane, needs, now_ms)
  local cfg = pane:config()
  local wait_ms = zeno.duration_ms(cfg[needs.after or "settle"])
  local parent = zeno.pane(pane.parent)

  if now_ms < needs.from_ms + wait_ms then
    zeno.again{ at_ms = needs.from_ms + wait_ms }
  elseif parent and not parent.in_reach then
    zeno.log.info("held", { helper = pane.pane, parent = pane.parent, need = needs.kind })
    zeno.again{ pane = pane.parent }
  else
    local operation = to_parent(pane, needs.kind, needs.episode)
    local known = pane:intent(operation)
    local body = known and known.data and known.data.body or parent_body(pane, needs, now_ms)
    zeno.post{
      to = pane.parent, between = { pane.pane, pane.parent }, about = pane.pane,
      operation = operation,
      expect = pane:expect("parent", table.unpack(needs.guard)), unless = { "out_of_reach" },
      body = body,
      data = { log = "told", body = body,
               fields = { helper = pane.pane, parent = pane.parent, need = needs.kind } },
    }
  end

  if needs.kind == "blocked" then
    local at_ms = needs.since_ms + zeno.duration_ms(cfg.escalate_after)
    if now_ms < at_ms then
      zeno.again{ at_ms = at_ms }
    elseif zeno.person.in_reach then
      zeno.post{ to = "@human", track_reply = true,
        about = pane.pane, operation = "person:" .. pane.pane .. ":" .. needs.episode,
        expect = pane:expect("block"),
        body = string.format(
          "%s, a helper of %s, has been at a dialog for %s, and its parent has not answered it. "
            .. "Only somebody at its pane can answer it now, so Zeno tells you, once. "
            .. "`zeno pane show --pane %s` brings it forward.",
          shown(pane), parent and shown(parent) or pane.parent,
          span(now_ms - needs.since_ms), address(pane)),
        data = { log = "escalated", fields = { helper = pane.pane } },
      }
    end
  end
end

local function watch_helper(pane, now_ms)
  local asks, needs = question(pane), need(pane, now_ms)
  if needs then tell(pane, needs, now_ms) end
  if asks then tell(pane, asks, now_ms) end
end

-- When an orphan may close: once it has been at rest, as an orphan, for its settle time.
local function close_at_ms(pane)
  if not pane.rest then return nil end
  return math.max(pane.rest.since_ms, pane.orphan.since_ms)
    + zeno.duration_ms(pane:config().settle)
end

local function watch_orphan(pane, now_ms)
  local orphan, closes_at_ms = pane.orphan, close_at_ms(pane)
  if closes_at_ms and now_ms >= closes_at_ms then
    return pane:close{
      operation = "orphan:" .. pane.pane .. ":" .. orphan.number, with_parent = true,
      expect = pane:expect("orphan", "rest"),
      data = { log = "orphans_closed", fields = { parent = orphan.parent } },
    }
  elseif closes_at_ms then
    zeno.again{ at_ms = closes_at_ms }
  end

  -- One notice for each closing of a parent, naming its orphans on this daemon that are not
  -- about to close.
  local notice_at_ms = orphan.since_ms + zeno.duration_ms(zeno.config.settle)
  if now_ms < notice_at_ms then return zeno.again{ at_ms = notice_at_ms } end
  if not zeno.person.in_reach then return end
  local running = {}
  for _, other in ipairs(zeno.panes{ owned = true, parent = orphan.parent }) do
    if other.orphan and not other.orphan.kept and other:config().enabled ~= false then
      local at_ms = close_at_ms(other)
      if not at_ms or now_ms < at_ms then table.insert(running, name(other)) end
    end
  end
  if #running == 0 then return end
  table.sort(running)
  local closing = orphan.parent_closing
  local episode = closing == 0 and ("0:" .. orphan.since_ms) or closing
  zeno.post{ to = "@human", track_reply = true,
    between = { "@human", orphan.parent }, about = pane.pane,
    operation = "orphans:" .. orphan.parent .. ":" .. episode,
    expect = pane:expect("orphan"),
    body = orphans_body(orphan, running),
    data = { log = "orphans_told", fields = { parent = orphan.parent } },
  }
end

zeno.watch_panes(
  { "pane.state", "pane.turn", "pane.unread_input", "pane.parent", "pane.facts", "person.reach" },
  { owned = true, helper = true },
  function(pane)
    local now_ms = zeno.now_ms()
    if not pane.orphan then return watch_helper(pane, now_ms) end
    -- An orphan a person took over is theirs: it is neither closed nor reported on.
    if not pane.orphan.kept then return watch_orphan(pane, now_ms) end
  end)

-- Today's log lines, each written when the thing it names has happened.
zeno.on("intent.ended", function(ev)
  if ev.outcome == "done" and not ev.already and ev.data then
    zeno.log.info(ev.data.log, ev.data.fields)
  end
end)
