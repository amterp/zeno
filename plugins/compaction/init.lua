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
--
-- Each crossing is an operation of its own, named for its pane, its context and its count: under
-- one name a compaction that is done stays done, and the next crossing would compact nothing.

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
  local keep = takes_focus and "<what to keep> " or ""
  local backstop = compact_at
    and string.format(" Muster compacts you itself at %d%%.", math.floor(compact_at))
    or ""
  return string.format(
    "Your context is %.0f%% full, past the %d%% this pane is set to be reminded at. If you "
      .. "have not compacted since this was sent, compact yourself at your next clean break: "
      .. "`muster pane compact %s--then <prompt to carry on>`.%s",
    used, math.floor(nudge_at), keep, backstop)
end

local function operation(kind, pane, s)
  return table.concat({ kind, pane.id, s:get("context"), s:get(kind .. "_count") or 0 }, ":")
end

-- Ends a crossing that had its one try, so the next one is another operation.
local function leave(kind, flag, s)
  if s:get(flag) then s:set(kind .. "_count", (s:get(kind .. "_count") or 0) + 1) end
  s:delete(flag)
end

-- Takes back a compaction this plugin asked for and nobody typed yet. Only while one is asked,
-- and once.
local function withdraw(pane, s)
  if s:get("asking") == true then
    s:set("asking", "cancelling")
    pane:cancel(operation("threshold", pane, s))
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
    -- is for an operation of that context, which `intent.ended` no longer takes.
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
      local asked = pane:compact{
        operation = operation("threshold", pane, s),
        expect = { context_generation = context }, unless = { "pending" },
        -- A try nobody answered is asked again as soon as its ending is heard.
        retry_after = "0s",
      }
      if not asked.outcome then
        s:set("asking", true)
        muster.log.info("compacting", { pane = pane.id, context_used = used, threshold = at })
      elseif asked.submission then
        -- Answered from what the daemon remembers of this crossing: it had its try.
        s:set("crossed", true)
      end
    end
  else
    leave("threshold", "crossed", s)
    -- The threshold moved or was turned off.
    withdraw(pane, s)
  end

  local due = nudge and pane.can.compact and used >= nudge and (not at or used < at)
  if due then
    if not s:get("nudged") and not s:get("nudging") then
      local posting = muster.post{
        retry_after = "0s",
        to = pane.id, alone = true, operation = operation("nudge", pane, s),
        expect = { context_generation = context }, unless = { "pending" },
        body = nudge_body(used, nudge, at, pane.can.compact_focus),
      }
      if not posting.outcome then
        s:set("nudging", true)
      elseif posting.submission then
        s:set("nudged", true)
      end
    end
  elseif not nudge or used < nudge then
    leave("nudge", "nudged", s)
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

muster.on("intent.ended", function(ev)
  local pane = muster.pane(ev.pane)
  if not pane then return end
  local s = pane:store()
  -- An ending for another context or an earlier crossing names another operation.
  local threshold = ev.operation == operation("threshold", pane, s)
  if not threshold and ev.operation ~= operation("nudge", pane, s) then return end
  s:delete(threshold and "asking" or "nudging")
  local guard = ev.reason == "guard" and ev.guard

  if threshold then
    if ev.outcome == "cancelled" or ev.reason == "no_answer" then
      -- The threshold may have come back under the context while the cancel was on its way. A
      -- try nobody answered is asked again under its name, and the daemon that acts answers
      -- from what it remembers of it.
      from_pane(pane)
    elseif ev.outcome == "refused" and ev.reason == "rate_limited" then
      muster.after("1m", function() from_pane(muster.pane(ev.pane)) end)
    else
      -- Done, refused, given up or replaced by a person's: the threshold has had its one try.
      s:set("crossed", true)
    end
  elseif ev.outcome == "done" then
    s:set("nudged", true)
    if not ev.already then
      muster.log.info("nudged", { pane = pane.id, context_used = pane.facts.context_used })
    end
  elseif ev.reason == "interrupted" then
    -- It may have been posted, and a second copy is worse than none.
    s:set("nudged", true)
  elseif guard ~= "pending" and guard ~= "context_generation" then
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
