-- Compacts an agent's context once it is `compact_at` percent full, and before that, at
-- `nudge_at`, tells the agent to compact itself at its next clean break.
--
-- Each fires once per crossing: reports arrive every few seconds while a context stays past a
-- threshold, so the context has to fall below it before it can cross it again. What a pane has
-- had is kept in its store against the context it was about, so a new session, a clear or a
-- compaction starts it afresh, even when the event saying so was lost.
--
-- A flag is set when the daemon says what became of a request, never when it is submitted: a
-- request a restart or a handoff dropped leaves no flag, and is asked again. While one is in
-- flight nothing else is asked for the pane, since reports keep coming before it ends. Being in
-- flight is about one context too: the answer can arrive after its pane closed, where it cannot
-- reach the pane's store, and the pane can come back with that store.

-- A threshold is a whole percent from 1 to 100, rounded as the daemon rounds the one it shows
-- (`muster pane compaction`); under 1 is off, since a threshold of 0 would compact every context
-- as soon as it reported.
local function percent(value)
  if type(value) ~= "number" then return nil end
  local whole = math.floor(value + 0.5)
  if whole >= 1 then return math.min(whole, 100) end
end

local function nudge_body(used, nudge_at, compact_at, takes_focus)
  -- A compaction that takes nothing to keep refuses one, so the command must not offer it.
  local keep = takes_focus and '--focus "<what to keep>" ' or ""
  local backstop = compact_at
    and string.format(" Muster compacts you itself at %d%%.", math.floor(compact_at))
    or ""
  return string.format(
    "Your context is %.0f%% full, past the %d%% this pane is set to be reminded at. If you "
      .. "have not compacted since this was sent, compact yourself at your next clean break: "
      .. "`muster pane compact %s--then <prompt to carry on>`.%s",
    used, math.floor(nudge_at), keep, backstop)
end

-- Takes back a compaction this plugin asked for and nobody typed yet. Only while one is asked,
-- since a cancel spends the pane's rate like any request.
local function withdraw(pane, s)
  if s:get("asking") == true then
    s:set("asking", "cancelling")
    pane:cancel("threshold")
  end
end

-- Judges one pane. `used` and `context` come from the event when there is one, so that a report
-- is judged against the context it was about, and from the pane otherwise.
local function judge(pane, used, context)
  if not pane or not pane.owned or not pane.harness then return end
  local s, cfg = pane:store(), pane:config()
  if s:get("context") ~= context then
    s:set("context", context)
    s:delete("crossed")
    s:delete("nudged")
    s:delete("nudge_said")
    -- A request still in flight for the old context is refused for the change, and its answer
    -- fails the context check in `intent.done`.
    s:delete("asking")
    s:delete("nudging")
  end
  -- Turned off for this pane, by a directory or a harness: a pane's own events no longer come,
  -- but a change of settings or a restart still judges every pane.
  if cfg.enabled == false then return withdraw(pane, s) end
  if not used or pane.facts.compacting then return end

  local at, nudge = percent(cfg.compact_at), percent(cfg.nudge_at)
  if at and used >= at then
    if not s:get("crossed") and not s:get("asking") and pane.can.compact then
      local asked = pane:compact{ op = "threshold", expect_context = context, unless_pending = true }
      if asked then
        s:set("asking", true)
        muster.log.info("compacting", { pane = pane.id, context_used = used, threshold = at })
      end
    end
  else
    s:delete("crossed")
    -- The threshold moved or was turned off.
    withdraw(pane, s)
  end

  local due = nudge and pane.can.compact and used >= nudge and (not at or used < at)
  if due then
    if not s:get("nudged") and not s:get("nudging") then
      local posting = muster.post{
        to = pane.id, alone = true, op = "nudge",
        expect_context = context, unless_pending = true,
        body = nudge_body(used, nudge, at, pane.can.compact_focus),
      }
      if posting then s:set("nudging", true) end
    end
  elseif not nudge or used < nudge then
    s:delete("nudged")
    s:delete("nudge_said")
  end
end

local function from_pane(pane)
  if pane then judge(pane, pane.facts.context_used, pane.context_generation) end
end

local function everyone()
  for _, pane in ipairs(muster.panes{ owned = true }) do from_pane(pane) end
end

muster.on("pane.facts", function(ev)
  judge(muster.pane(ev.pane), ev.facts.context_used, ev.context_generation)
end)
muster.on("pane.session", function(ev) judge(muster.pane(ev.pane), nil, ev.context_generation) end)
muster.on("pane.agent", function(ev) judge(muster.pane(ev.pane), nil, ev.context_generation) end)
muster.on("pane.moved", function(ev) from_pane(muster.pane(ev.pane)) end)
muster.on("pane.opened", function(ev)
  -- Nothing asked for a pane survives its closing, but its store comes back with whatever was in
  -- flight then.
  local pane = muster.pane(ev.pane)
  if not pane then return end
  pane:store():delete("asking")
  pane:store():delete("nudging")
  from_pane(pane)
end)
muster.on("config.changed", everyone)
muster.on("resync", everyone)
muster.on("daemon.started", function()
  -- Nothing this plugin asked for survives a restart or a handoff, so nothing is in flight.
  for _, pane in ipairs(muster.panes{ owned = true }) do
    pane:store():delete("asking")
    pane:store():delete("nudging")
  end
  everyone()
end)

muster.on("intent.done", function(ev)
  if ev.op ~= "threshold" and ev.op ~= "nudge" then return end
  if ev.outcome == "lost" then return muster.retry(ev) end
  local pane = muster.pane(ev.pane)
  if not pane then return end
  local s = pane:store()
  s:delete(ev.op == "threshold" and "asking" or "nudging")
  if s:get("context") ~= ev.context_generation then return end

  if ev.op == "threshold" then
    if ev.outcome == "cancelled" then
      -- The threshold may have come back under the context while the cancel was on its way.
      from_pane(pane)
    elseif ev.outcome == "refused" and ev.reason == "rate_limited" then
      muster.after("1m", function() from_pane(muster.pane(ev.pane)) end)
    else
      -- Done, refused, given up or replaced by a person's: the threshold has had its one try.
      s:set("crossed", true)
    end
  elseif ev.outcome == "done" then
    s:set("nudged", true)
    muster.log.info("nudged", { pane = pane.id, context_used = pane.facts.context_used })
  elseif ev.reason ~= "pending" and ev.reason ~= "context_changed" then
    -- What frees a nudge refused for those two sends an event of its own: the compaction that
    -- was pending ends and changes the facts, and a new context changes the session. Nothing
    -- does for the rest, so it is judged again in a minute.
    if not s:get("nudge_said") then
      s:set("nudge_said", true)
      muster.log.warn("nudge_not_posted", {
        pane = pane.id,
        why = ev.reason or ev.outcome,
        impact = "the agent was not told to compact itself; it is tried again in a minute while "
          .. "its context stays past the threshold",
        check = "whether messages reach this pane at all (`muster msg post`)",
      })
    end
    muster.after("1m", function() from_pane(muster.pane(ev.pane)) end)
  end
end)
