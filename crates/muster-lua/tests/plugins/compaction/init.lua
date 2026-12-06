-- `compaction` as docs/contracts.md section 8.1 writes it: one watch, and no flag for what was
-- asked, no table of what is in flight and no retry timer. The built-in plugin in `plugins/` is
-- still the one daemons run; this copy holds the runtime to the design's own example.

local function percent(value)
  if type(value) ~= "number" then return nil end
  local whole = math.floor(value + 0.5)
  if whole >= 1 then return math.min(whole, 100) end
end

local function nudge_body(used, nudge_at, compact_at, takes_focus)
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

muster.watch_panes({ "pane.facts", "pane.session", "pane.harness", "pane.moved" },
  { owned = true },
  function(pane)
    if not pane.harness or not pane.can.compact then return end
    local used = pane.facts.context_used
    local episode = pane.id .. ":" .. pane.context_generation
    -- The design reads `pane.compacting_itself`, which a pane does not carry yet.
    if pane.facts.compacting then
      -- An agent compacting its own context is left to it: what is queued is taken back,
      -- and what was already said for this crossing stays said.
      pane:cancel("threshold:" .. episode)
      return pane:cancel("nudge:" .. episode)
    end
    if not used then return end

    local cfg = pane:config()
    local at, nudge = percent(cfg.compact_at), percent(cfg.nudge_at)
    local guards = pane:expect("context_generation", "compacting_itself")
    local past_at = at and used >= at

    if past_at then
      pane:compact{
        operation = "threshold:" .. episode, expect = guards, unless = { "pending" },
        retry_after = false,
      }
    else
      -- Under the threshold, or the threshold moved: the next crossing is a new one.
      pane:forget("threshold:" .. episode)
    end

    if not (nudge and used >= nudge) then
      -- Under its threshold, or the threshold moved or went: the next crossing is a new one.
      pane:forget("nudge:" .. episode)
    elseif past_at then
      -- The compaction takes over. A nudge not posted yet is taken back, and one that was
      -- posted stays said.
      pane:cancel("nudge:" .. episode)
    else
      muster.post{
        to = pane.id, alone = true, operation = "nudge:" .. episode,
        expect = guards, unless = { "pending" }, retry_after = "1m",
        body = nudge_body(used, nudge, at, pane.can.compact_focus),
      }
    end
  end)

muster.on("intent.ended", function(ev)
  if ev.outcome == "done" and not ev.already then
    muster.log.info(ev.intent == "compact" and "compacted" or "nudged", { pane = ev.pane })
  elseif ev.intent == "post" and ev.attempt == 1 then
    muster.log.warn("nudge_not_posted", {
      pane = ev.pane, why = ev.reason or ev.outcome,
      impact = "the agent was not told to compact itself; it is tried again in a minute while "
        .. "its context stays past the threshold",
      check = "whether messages reach this pane at all (`muster msg post`)",
    })
  end
end)
